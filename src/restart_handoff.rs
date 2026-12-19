//! What an installed SeedDesk and the build it restarts into must agree on,
//! and nothing more.
//!
//! **Restart SeedDesk** is carried out by the restart worker of the SeedDesk
//! that is running, which is older than the build it installs. That worker
//! never judges the new build: a format it does not know — a catalog field, a
//! bundle layout, a receipt version — would otherwise refuse every restart
//! into it, and a complete rewrite has to restart as well as a one-line
//! change. So the worker finds the build kept for the canonical commit,
//! copies its bytes into root-owned staging without reading them, and runs
//! that build's own `seeddeskctl` with the one invocation below. The new
//! controller makes every check, the installation and the launch with its own
//! knowledge, and its exit status says whether the running SeedDesk was left
//! standing. When the new version fails after the running one was stopped,
//! the worker restores the previous version with its own launch over its own
//! snapshot of the installed bytes, which it does understand.
//!
//! Everything in this file is frozen. Every installed worker keeps the copy
//! it was built with, so changing a value, a rule or an argument here breaks
//! Restart from every SeedDesk already installed, and nothing on the new side
//! can repair that. The tests at the end pin each part literally; one that
//! fails is the contract saying so, never a test to update. A different
//! contract gets a new marker argument beside [`HANDOFF_ARGUMENT`], and every
//! controller keeps accepting this one for as long as an installed worker may
//! send it. `AGENTS.md` and `docs/HOT_RELOAD.md` state the rule.
//!
//! The contract, whole:
//!
//! - **Where.** The build kept for a commit is the directory
//!   [`KEPT_BUILD_STORE_RELATIVE`]`/<commit>` below the canonical checkout's
//!   Git common directory, named by the commit's full lowercase hexadecimal
//!   object name.
//! - **What.** It is a flat directory, owned by the desktop user, of regular
//!   files only, one of which is the executable [`KEPT_BUILD_CONTROLLER`].
//!   Every file is copied byte for byte under its own name; one with any
//!   execute bit is staged at [`STAGED_EXECUTABLE_MODE`], any other at
//!   [`STAGED_FILE_MODE`], in a root-owned directory at
//!   [`STAGED_DIRECTORY_MODE`]. A symbolic link, a subdirectory or anything
//!   else refuses the copy, and so does a build beyond the limits below.
//! - **Exclusion.** The worker holds the exclusive `flock` on
//!   [`CANONICAL_OPERATION_LOCK_RELATIVE`] from before it reads the checkout
//!   until the restart is over, and everything that writes a kept build holds
//!   that lock while writing. The copy also compares every entry's identity
//!   before and after, and refuses a build that changed under it.
//! - **Login.** The running SeedDesk is replaced inside the login it runs
//!   in. The worker keeps that login open with its own record at
//!   [`WORKER_LOGIN_RECORD_PATH`], in its own version's format, from before
//!   the handoff until the restart is over. The new controller only stops the
//!   running broker, whose exit handling reads that record, and never writes
//!   or removes it.
//! - **Invocation.** As root, `<release>/seeddeskctl` with exactly the
//!   arguments of [`HandoffRequest::arguments`], the environment
//!   `PATH=`[`HANDOFF_SEARCH_PATH`] and nothing else, the working directory
//!   `/`, standard input from `/dev/null`, and standard output and error
//!   inherited from the restart service, whose journal identifier is
//!   `seeddesk`. The release directory stays in place until the controller
//!   exits, and is removed afterwards.
//! - **Answer.** Exit status 0: the new version is running. Exit status
//!   [`HANDOFF_LEFT_RUNNING_EXIT_CODE`]: refused before anything was stopped,
//!   so the running SeedDesk still stands. Any other status, or death by a
//!   signal: the running SeedDesk may have been stopped.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
};

use anyhow::{bail, ensure, Context, Result};

/// Where kept builds live, below the Git common directory.
pub const KEPT_BUILD_STORE_RELATIVE: &str = "seeddesk/canonical-builds";
/// The lock every canonical operation, and the whole restart, holds.
pub const CANONICAL_OPERATION_LOCK_RELATIVE: &str = "seeddesk/canonical-operation.lock";
/// The worker's record that keeps the running login open while the broker it
/// replaces stops. What it holds is the worker's own version's business; the
/// controller handed a restart never writes or removes it.
pub const WORKER_LOGIN_RECORD_PATH: &str = "/run/seeddesk-restart-keeps-login";
/// The one file of a kept build the worker knows by name.
pub const KEPT_BUILD_CONTROLLER: &str = "seeddeskctl";
/// The first argument of the restart invocation.
pub const HANDOFF_ARGUMENT: &str = "--seeddesk-restart-v1";
/// The whole environment of the restart invocation is `PATH` set to this.
pub const HANDOFF_SEARCH_PATH: &str = "/usr/bin:/bin";
/// The new controller refused before stopping anything.
pub const HANDOFF_LEFT_RUNNING_EXIT_CODE: i32 = 75;
pub const MAX_KEPT_BUILD_ENTRIES: usize = 4096;
pub const MAX_KEPT_BUILD_FILE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_KEPT_BUILD_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const STAGED_EXECUTABLE_MODE: u32 = 0o555;
pub const STAGED_FILE_MODE: u32 = 0o444;
pub const STAGED_DIRECTORY_MODE: u32 = 0o555;

/// The directory a build kept for `commit` occupies, whether or not one is.
pub fn kept_build_directory(git_common_directory: &Path, commit: &str) -> Result<PathBuf> {
    validate_commit(commit)?;
    Ok(git_common_directory
        .join(KEPT_BUILD_STORE_RELATIVE)
        .join(commit))
}

/// Whether a build is kept for `commit` that a restart could hand off to.
///
/// Absence is `false`; a directory that is there but holds no controller is
/// an error, because building the commit again cannot repair it.
pub fn kept_build_is_present(git_common_directory: &Path, commit: &str) -> Result<bool> {
    let directory = kept_build_directory(git_common_directory, commit)?;
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect the kept build {}", directory.display()))
        }
    };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "the kept build {} is not a directory",
        directory.display()
    );
    let controller = directory.join(KEPT_BUILD_CONTROLLER);
    let controller_metadata = fs::symlink_metadata(&controller)
        .with_context(|| format!("the kept build {} has no controller", directory.display()))?;
    ensure!(
        controller_metadata.file_type().is_file() && controller_metadata.mode() & 0o111 != 0,
        "the kept build's controller {} is not an executable regular file",
        controller.display()
    );
    Ok(true)
}

/// Open the build kept for `commit`, or report that none is.
///
/// The caller runs as the desktop user while it does this, so the directory
/// has to be that user's own and is never reached through a final symbolic
/// link.
pub fn open_kept_build(git_common_directory: &Path, commit: &str) -> Result<Option<File>> {
    let directory = kept_build_directory(git_common_directory, commit)?;
    let descriptor = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&directory)
    {
        Ok(descriptor) => descriptor,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open the kept build {}", directory.display()))
        }
    };
    let metadata = descriptor.metadata()?;
    ensure!(
        metadata.is_dir() && metadata.uid() == effective_uid(),
        "the kept build {} is not a directory of the desktop user's own",
        directory.display()
    );
    Ok(Some(descriptor))
}

/// One file a copy staged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedFile {
    pub name: OsString,
    pub executable: bool,
}

/// The mode a staged file takes once its copy belongs to root.
#[must_use]
pub const fn staged_mode(executable: bool) -> u32 {
    if executable {
        STAGED_EXECUTABLE_MODE
    } else {
        STAGED_FILE_MODE
    }
}

/// Copy every file of the kept build open at `source` into `destination`, an
/// empty directory this process owns, byte for byte and without reading what
/// any of it means.
///
/// The copies are private to this process's user until the caller hands them
/// to root at [`staged_mode`]; the directory listing is compared before and
/// after, so a build that changed while it was copied is refused rather than
/// staged half old and half new.
pub fn copy_kept_build(source: &File, destination: &File) -> Result<Vec<StagedFile>> {
    let destination_metadata = destination.metadata()?;
    ensure!(
        destination_metadata.is_dir() && destination_metadata.uid() == effective_uid(),
        "the restart staging directory is not this process's own"
    );
    ensure!(
        fs::read_dir(pinned(destination))
            .context("list the restart staging directory")?
            .next()
            .is_none(),
        "the restart staging directory is not empty"
    );
    let before = kept_build_listing(source)?;
    let mut staged = Vec::with_capacity(before.len());
    for (name, identity) in &before {
        copy_kept_file(source, destination, name, identity)?;
        staged.push(StagedFile {
            name: name.clone(),
            executable: identity.executable(),
        });
    }
    let after = kept_build_listing(source)?;
    ensure!(
        after == before,
        "the kept build changed while it was copied"
    );
    destination
        .sync_all()
        .context("sync the restart staging directory")?;
    Ok(staged)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EntryIdentity {
    device: u64,
    inode: u64,
    mode: u32,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl EntryIdentity {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    const fn executable(&self) -> bool {
        self.mode & 0o111 != 0
    }
}

fn kept_build_listing(directory: &File) -> Result<BTreeMap<OsString, EntryIdentity>> {
    let mut entries = BTreeMap::new();
    let mut total = 0_u64;
    for entry in fs::read_dir(pinned(directory)).context("list the kept build")? {
        let entry = entry.context("list the kept build")?;
        let name = entry.file_name();
        ensure!(
            entries.len() < MAX_KEPT_BUILD_ENTRIES,
            "the kept build holds more than {MAX_KEPT_BUILD_ENTRIES} files"
        );
        let metadata = fs::symlink_metadata(entry.path())
            .with_context(|| format!("inspect {name:?} in the kept build"))?;
        ensure!(
            metadata.file_type().is_file(),
            "{name:?} in the kept build is not a regular file, and a kept build is a flat directory of regular files"
        );
        ensure!(
            metadata.len() <= MAX_KEPT_BUILD_FILE_BYTES,
            "{name:?} in the kept build is larger than {MAX_KEPT_BUILD_FILE_BYTES} bytes"
        );
        total += metadata.len();
        ensure!(
            total <= MAX_KEPT_BUILD_BYTES,
            "the kept build is larger than {MAX_KEPT_BUILD_BYTES} bytes"
        );
        entries.insert(name, EntryIdentity::of(&metadata));
    }
    let controller = entries
        .get(OsStr::new(KEPT_BUILD_CONTROLLER))
        .with_context(|| format!("the kept build has no {KEPT_BUILD_CONTROLLER}"))?;
    ensure!(
        controller.executable(),
        "{KEPT_BUILD_CONTROLLER} in the kept build is not executable"
    );
    Ok(entries)
}

fn copy_kept_file(
    source: &File,
    destination: &File,
    name: &OsStr,
    expected: &EntryIdentity,
) -> Result<()> {
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(pinned(source).join(name))
        .with_context(|| format!("open {name:?} in the kept build"))?;
    ensure!(
        EntryIdentity::of(&input.metadata()?) == *expected,
        "{name:?} in the kept build changed before it was copied"
    );
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if expected.executable() { 0o500 } else { 0o400 })
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(pinned(destination).join(name))
        .with_context(|| format!("stage {name:?} for the restart"))?;
    let copied = io::copy(
        &mut Read::by_ref(&mut input).take(expected.bytes + 1),
        &mut output,
    )
    .with_context(|| format!("copy {name:?} from the kept build"))?;
    ensure!(
        copied == expected.bytes && EntryIdentity::of(&input.metadata()?) == *expected,
        "{name:?} in the kept build changed while it was copied"
    );
    output
        .sync_all()
        .with_context(|| format!("sync the staged {name:?}"))?;
    Ok(())
}

/// The one way an installed restart worker starts the controller of the
/// build it restarts into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffRequest {
    /// The root-owned staged copy of the kept build.
    pub release: PathBuf,
    /// The canonical checkout the running SeedDesk was started from.
    pub project_root: PathBuf,
    /// The commit the build was kept for.
    pub commit: String,
    /// The desktop user whose session restarts.
    pub uid: u32,
}

impl HandoffRequest {
    /// The executable the worker runs: the staged copy's own controller.
    #[must_use]
    pub fn controller(&self) -> PathBuf {
        self.release.join(KEPT_BUILD_CONTROLLER)
    }

    /// Every argument after the program, in their frozen order.
    #[must_use]
    pub fn arguments(&self) -> Vec<OsString> {
        vec![
            OsString::from(HANDOFF_ARGUMENT),
            self.release.clone().into_os_string(),
            self.project_root.clone().into_os_string(),
            OsString::from(&self.commit),
            OsString::from(self.uid.to_string()),
        ]
    }

    /// The complete invocation, ready to run.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut command = Command::new(self.controller());
        command
            .args(self.arguments())
            .env_clear()
            .env("PATH", HANDOFF_SEARCH_PATH)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        command
    }

    /// Read the invocation back from a controller's arguments after its
    /// program name. Anything not starting with [`HANDOFF_ARGUMENT`] is not
    /// a restart handoff, and answers `None`.
    pub fn parse(arguments: &[OsString]) -> Option<Result<Self>> {
        let (first, rest) = arguments.split_first()?;
        if first != OsStr::new(HANDOFF_ARGUMENT) {
            return None;
        }
        Some(Self::parse_fields(rest))
    }

    fn parse_fields(fields: &[OsString]) -> Result<Self> {
        let [release, project_root, commit, uid] = fields else {
            bail!(
                "{HANDOFF_ARGUMENT} takes exactly a release directory, a project root, a commit and a user identity"
            );
        };
        let release = PathBuf::from(release);
        let project_root = PathBuf::from(project_root);
        ensure!(
            release.is_absolute() && project_root.is_absolute(),
            "{HANDOFF_ARGUMENT} takes absolute paths"
        );
        let commit = commit
            .to_str()
            .context("the restart commit is not text")?
            .to_owned();
        validate_commit(&commit)?;
        let uid = uid
            .to_str()
            .and_then(|uid| uid.parse::<u32>().ok())
            .filter(|uid| *uid != 0)
            .context("the restart user identity is not a non-root user")?;
        Ok(Self {
            release,
            project_root,
            commit,
            uid,
        })
    }
}

/// What the restart invocation said about the running SeedDesk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffExit {
    /// The new version is running.
    Restarted,
    /// Refused before anything was stopped.
    LeftRunning,
    /// Failed, perhaps after the running SeedDesk was stopped.
    MayHaveStopped,
    /// The controller could not be started at all, so it touched nothing.
    NotStarted,
}

impl HandoffExit {
    #[must_use]
    pub fn of(status: &io::Result<ExitStatus>) -> Self {
        match status {
            Err(_) => Self::NotStarted,
            Ok(status) if status.success() => Self::Restarted,
            Ok(status) if status.code() == Some(HANDOFF_LEFT_RUNNING_EXIT_CODE) => {
                Self::LeftRunning
            }
            Ok(_) => Self::MayHaveStopped,
        }
    }
}

/// How a status reads in the journal, signal included.
#[must_use]
pub fn describe_status(status: &io::Result<ExitStatus>) -> String {
    match status {
        Err(error) => format!("could not be started: {error}"),
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("exited with status {code}"),
            (None, Some(signal)) => format!("was killed by signal {signal}"),
            (None, None) => format!("ended with {status}"),
        },
    }
}

fn validate_commit(commit: &str) -> Result<()> {
    ensure!(
        matches!(commit.len(), 40 | 64)
            && commit
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "a kept build is named by a full lowercase hexadecimal commit"
    );
    Ok(())
}

fn pinned(directory: &File) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        directory.as_raw_fd()
    ))
}

fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// Every value an installed worker carries, literally. A failure here is
    /// a change that breaks Restart from every SeedDesk already installed:
    /// undo it, or add a new marker argument beside this one.
    #[test]
    fn the_frozen_restart_contract_is_exactly_this() {
        assert_eq!(KEPT_BUILD_STORE_RELATIVE, "seeddesk/canonical-builds");
        assert_eq!(
            CANONICAL_OPERATION_LOCK_RELATIVE,
            "seeddesk/canonical-operation.lock"
        );
        assert_eq!(
            WORKER_LOGIN_RECORD_PATH,
            "/run/seeddesk-restart-keeps-login"
        );
        assert_eq!(KEPT_BUILD_CONTROLLER, "seeddeskctl");
        assert_eq!(HANDOFF_ARGUMENT, "--seeddesk-restart-v1");
        assert_eq!(HANDOFF_SEARCH_PATH, "/usr/bin:/bin");
        assert_eq!(HANDOFF_LEFT_RUNNING_EXIT_CODE, 75);
        assert_eq!(MAX_KEPT_BUILD_ENTRIES, 4096);
        assert_eq!(MAX_KEPT_BUILD_FILE_BYTES, 1 << 30);
        assert_eq!(MAX_KEPT_BUILD_BYTES, 8 << 30);
        assert_eq!(STAGED_EXECUTABLE_MODE, 0o555);
        assert_eq!(STAGED_FILE_MODE, 0o444);
        assert_eq!(STAGED_DIRECTORY_MODE, 0o555);
        assert_eq!(staged_mode(true), 0o555);
        assert_eq!(staged_mode(false), 0o444);

        assert_eq!(
            kept_build_directory(Path::new("/home/u/SeedDesk/.git"), COMMIT).unwrap(),
            Path::new("/home/u/SeedDesk/.git/seeddesk/canonical-builds").join(COMMIT)
        );
        let sha256 = "a".repeat(64);
        assert!(kept_build_directory(Path::new("/g"), &sha256).is_ok());
        for refused in [
            "0123456789ABCDEF0123456789ABCDEF01234567",
            "0123456",
            "../../../../../../../../../../../etc/passwd",
            "",
        ] {
            assert!(kept_build_directory(Path::new("/g"), refused).is_err());
        }

        let request = HandoffRequest {
            release: PathBuf::from("/var/lib/seeddesk/.restart-launch-x/accepted"),
            project_root: PathBuf::from("/home/u/SeedDesk"),
            commit: COMMIT.to_owned(),
            uid: 1000,
        };
        assert_eq!(
            request.controller().as_os_str().as_bytes(),
            b"/var/lib/seeddesk/.restart-launch-x/accepted/seeddeskctl"
        );
        assert_eq!(
            request.arguments(),
            [
                "--seeddesk-restart-v1",
                "/var/lib/seeddesk/.restart-launch-x/accepted",
                "/home/u/SeedDesk",
                COMMIT,
                "1000",
            ]
            .map(OsString::from)
        );
        let command = request.command();
        assert_eq!(
            command.get_program(),
            "/var/lib/seeddesk/.restart-launch-x/accepted/seeddeskctl"
        );
        assert_eq!(command.get_current_dir(), Some(Path::new("/")));
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            [(OsStr::new("PATH"), Some(OsStr::new("/usr/bin:/bin")))]
        );
    }

    /// The old side writes these arguments and the new side reads them, so
    /// both directions are proven against each other and against the literal.
    #[test]
    fn a_controller_reads_back_exactly_what_a_worker_sends() {
        let request = HandoffRequest {
            release: PathBuf::from("/var/lib/seeddesk/.restart-launch-y/accepted"),
            project_root: PathBuf::from("/srv/check out/SeedDesk"),
            commit: COMMIT.to_owned(),
            uid: 4242,
        };
        assert_eq!(
            HandoffRequest::parse(&request.arguments())
                .unwrap()
                .unwrap(),
            request
        );
        let literal = [
            "--seeddesk-restart-v1",
            "/r",
            "/p",
            "fedcba9876543210fedcba9876543210fedcba98",
            "1001",
        ]
        .map(OsString::from);
        assert_eq!(
            HandoffRequest::parse(&literal).unwrap().unwrap(),
            HandoffRequest {
                release: PathBuf::from("/r"),
                project_root: PathBuf::from("/p"),
                commit: "fedcba9876543210fedcba9876543210fedcba98".to_owned(),
                uid: 1001,
            }
        );
    }

    #[test]
    fn anything_else_is_not_a_handoff_or_is_refused_whole() {
        assert!(HandoffRequest::parse(&[]).is_none());
        assert!(HandoffRequest::parse(&[OsString::from("launch")]).is_none());
        assert!(HandoffRequest::parse(&[OsString::from("--seeddesk-restart-v2")]).is_none());
        for refused in [
            vec!["--seeddesk-restart-v1"],
            vec!["--seeddesk-restart-v1", "/r", "/p", COMMIT],
            vec!["--seeddesk-restart-v1", "/r", "/p", COMMIT, "1000", "extra"],
            vec!["--seeddesk-restart-v1", "r", "/p", COMMIT, "1000"],
            vec!["--seeddesk-restart-v1", "/r", "p", COMMIT, "1000"],
            vec!["--seeddesk-restart-v1", "/r", "/p", "HEAD", "1000"],
            vec!["--seeddesk-restart-v1", "/r", "/p", COMMIT, "0"],
            vec!["--seeddesk-restart-v1", "/r", "/p", COMMIT, "seedtest"],
        ] {
            let arguments = refused.into_iter().map(OsString::from).collect::<Vec<_>>();
            assert!(
                HandoffRequest::parse(&arguments).unwrap().is_err(),
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn the_exit_status_alone_says_what_happened_to_the_running_session() {
        let exited = |code: i32| Ok(ExitStatus::from_raw(code << 8));
        assert_eq!(HandoffExit::of(&exited(0)), HandoffExit::Restarted);
        assert_eq!(HandoffExit::of(&exited(75)), HandoffExit::LeftRunning);
        for code in [1, 2, 3, 74, 76, 101, 255] {
            assert_eq!(HandoffExit::of(&exited(code)), HandoffExit::MayHaveStopped);
        }
        let killed = Ok(ExitStatus::from_raw(libc::SIGKILL));
        assert_eq!(HandoffExit::of(&killed), HandoffExit::MayHaveStopped);
        assert_eq!(describe_status(&killed), "was killed by signal 9");
        assert_eq!(describe_status(&exited(75)), "exited with status 75");
        let unstarted = Err(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(HandoffExit::of(&unstarted), HandoffExit::NotStarted);
    }

    fn kept_build(common: &Path, files: &[(&str, &[u8], u32)]) -> PathBuf {
        let directory = kept_build_directory(common, COMMIT).unwrap();
        fs::create_dir_all(&directory).unwrap();
        for (name, contents, mode) in files {
            let path = directory.join(name);
            seeddesk_atomic_file::write(&path, contents).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
        }
        directory
    }

    fn open_directory(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(path)
            .unwrap()
    }

    fn copy_into_fresh_staging(common: &Path, staging: &Path) -> Result<Vec<StagedFile>> {
        fs::create_dir(staging).unwrap();
        let source = open_kept_build(common, COMMIT)?.context("no kept build")?;
        copy_kept_build(&source, &open_directory(staging))
    }

    /// The copy reads nothing it is given: a receipt in a format no version
    /// has written yet, a catalog field nobody knows and an arbitrary data
    /// file are bytes to stage like any other.
    #[test]
    fn a_kept_build_is_staged_byte_for_byte_whatever_it_contains() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("git");
        kept_build(
            &common,
            &[
                ("seeddeskctl", b"#!/bin/sh\nexit 0\n", 0o500),
                ("seeddesk", b"\x7fELF compositor", 0o500),
                (
                    ".seeddesk-canonical-build-receipt",
                    b"seeddesk-canonical-build-proof-v99\nnothing a v1 reader knows\n",
                    0o400,
                ),
                ("future-data.bin", &[0, 1, 2, 255], 0o644),
            ],
        );
        assert!(kept_build_is_present(&common, COMMIT).unwrap());

        let staging = scratch.path().join("accepted");
        let mut staged = copy_into_fresh_staging(&common, &staging).unwrap();
        staged.sort_by(|left, right| left.name.cmp(&right.name));
        assert_eq!(
            staged,
            [
                (".seeddesk-canonical-build-receipt", false),
                ("future-data.bin", false),
                ("seeddesk", true),
                ("seeddeskctl", true),
            ]
            .map(|(name, executable)| StagedFile {
                name: name.into(),
                executable
            })
        );
        assert_eq!(
            fs::read(staging.join(".seeddesk-canonical-build-receipt")).unwrap(),
            b"seeddesk-canonical-build-proof-v99\nnothing a v1 reader knows\n"
        );
        assert_eq!(
            fs::read(staging.join("future-data.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        for (name, mode) in [
            ("seeddeskctl", 0o500),
            ("seeddesk", 0o500),
            ("future-data.bin", 0o400),
        ] {
            assert_eq!(
                fs::metadata(staging.join(name)).unwrap().mode() & 0o777,
                mode,
                "{name}"
            );
        }
    }

    #[test]
    fn nothing_kept_is_absence_and_a_broken_build_is_an_error() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("git");
        assert!(!kept_build_is_present(&common, COMMIT).unwrap());
        assert!(open_kept_build(&common, COMMIT).unwrap().is_none());

        kept_build(&common, &[("seeddesk", b"compositor", 0o500)]);
        assert!(kept_build_is_present(&common, COMMIT).is_err());
        let error = copy_into_fresh_staging(&common, &scratch.path().join("a")).unwrap_err();
        assert!(
            format!("{error:#}").contains("has no seeddeskctl"),
            "{error:#}"
        );

        kept_build(&common, &[("seeddeskctl", b"not executable", 0o400)]);
        assert!(kept_build_is_present(&common, COMMIT).is_err());
        let error = copy_into_fresh_staging(&common, &scratch.path().join("b")).unwrap_err();
        assert!(format!("{error:#}").contains("not executable"), "{error:#}");
    }

    #[test]
    fn a_kept_build_is_a_flat_directory_of_regular_files() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("git");
        let directory = kept_build(&common, &[("seeddeskctl", b"controller", 0o500)]);

        fs::create_dir(directory.join("lib")).unwrap();
        let error = copy_into_fresh_staging(&common, &scratch.path().join("a")).unwrap_err();
        assert!(format!("{error:#}").contains("\"lib\""), "{error:#}");
        fs::remove_dir(directory.join("lib")).unwrap();

        std::os::unix::fs::symlink("/etc/hostname", directory.join("link")).unwrap();
        let error = copy_into_fresh_staging(&common, &scratch.path().join("b")).unwrap_err();
        assert!(
            format!("{error:#}").contains("not a regular file"),
            "{error:#}"
        );
        fs::remove_file(directory.join("link")).unwrap();

        assert_eq!(
            copy_into_fresh_staging(&common, &scratch.path().join("c"))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn the_kept_build_itself_is_never_reached_through_a_link() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("git");
        let elsewhere = scratch.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        seeddesk_atomic_file::write(elsewhere.join("seeddeskctl"), b"controller").unwrap();
        fs::set_permissions(
            elsewhere.join("seeddeskctl"),
            fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        let directory = kept_build_directory(&common, COMMIT).unwrap();
        fs::create_dir_all(directory.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &directory).unwrap();
        assert!(open_kept_build(&common, COMMIT).is_err());
        assert!(kept_build_is_present(&common, COMMIT).is_err());
    }

    #[test]
    fn staging_refuses_a_directory_that_already_holds_something() {
        let scratch = tempfile::tempdir().unwrap();
        let common = scratch.path().join("git");
        kept_build(&common, &[("seeddeskctl", b"controller", 0o500)]);
        let staging = scratch.path().join("accepted");
        fs::create_dir(&staging).unwrap();
        seeddesk_atomic_file::write(staging.join("planted"), b"x").unwrap();
        let source = open_kept_build(&common, COMMIT).unwrap().unwrap();
        let error = copy_kept_build(&source, &open_directory(&staging)).unwrap_err();
        assert!(format!("{error:#}").contains("not empty"), "{error:#}");
    }

    /// The invocation as the program on the other end actually receives it:
    /// arguments, the whole environment, working directory and standard
    /// input, read by a stand-in controller from its own `/proc` entry.
    #[test]
    fn the_new_controller_receives_exactly_the_frozen_invocation() {
        let scratch = tempfile::tempdir().unwrap();
        let release = scratch.path().join("release");
        fs::create_dir(&release).unwrap();
        let record = scratch.path().join("record");
        fs::create_dir(&record).unwrap();
        // The stand-in answers with whatever status the test left for it.
        seeddesk_test_seal::descriptors::write_executable(
            &release.join("seeddeskctl"),
            br#"#!/bin/sh
out="$2/../record"
printf '%s\n' "$0" "$@" > "$out/argv" # atomic-write: exempt read only after the stand-in exits
tr '\0' '\n' < /proc/$$/environ > "$out/environ" # atomic-write: exempt read only after the stand-in exits
readlink /proc/$$/cwd > "$out/cwd" # atomic-write: exempt read only after the stand-in exits
readlink /proc/$$/fd/0 > "$out/stdin" # atomic-write: exempt read only after the stand-in exits
exit "$(cat "$out/status")"
"#,
        )
        .unwrap();
        let request = HandoffRequest {
            release: release.clone(),
            project_root: PathBuf::from("/srv/SeedDesk"),
            commit: COMMIT.to_owned(),
            uid: 1000,
        };
        let answer = |status: &str| {
            seeddesk_atomic_file::write(record.join("status"), status).unwrap();
            HandoffExit::of(&request.command().status())
        };

        assert_eq!(answer("75"), HandoffExit::LeftRunning);
        assert_eq!(
            fs::read_to_string(record.join("argv")).unwrap(),
            format!(
                "{}\n--seeddesk-restart-v1\n{}\n/srv/SeedDesk\n{COMMIT}\n1000\n",
                release.join("seeddeskctl").display(),
                release.display()
            )
        );
        assert_eq!(
            fs::read_to_string(record.join("environ")).unwrap(),
            "PATH=/usr/bin:/bin\n"
        );
        assert_eq!(fs::read_to_string(record.join("cwd")).unwrap(), "/\n");
        assert_eq!(
            fs::read_to_string(record.join("stdin")).unwrap(),
            "/dev/null\n"
        );
        assert_eq!(answer("0"), HandoffExit::Restarted);
        assert_eq!(answer("1"), HandoffExit::MayHaveStopped);

        let missing = HandoffRequest {
            release: scratch.path().join("no-such-release"),
            ..request.clone()
        };
        assert_eq!(
            HandoffExit::of(&missing.command().status()),
            HandoffExit::NotStarted
        );
    }
}
