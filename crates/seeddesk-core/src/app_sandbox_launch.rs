//! The private folder of one sandboxed application launch, and the sandbox
//! identity read from it and from a process's `/.flatpak-info`.
//!
//! A sandboxed launch's runtime folder is bound writable into its sandbox, so
//! nothing the launch's own services rely on may live there. The broker makes
//! this folder beside it instead, which no sandbox binds:
//!
//! - [`IDENTITY`], the file the sandbox and its bus proxy both show at
//!   `/.flatpak-info`;
//! - [`BUS_DIRECTORY`], where the launch's bus daemon listens, reached only by
//!   the bus proxy and SeedDesk's own services;
//! - [`RUNTIME_DIRECTORY`], the daemon's `XDG_RUNTIME_DIR`, inherited by every
//!   service it starts;
//! - [`PROCESS`], which the session-bus holder writes before the program
//!   inside the sandbox runs: the sandbox's first process.
//!
//! The services that bus starts are told where the folder is ([`ENVIRONMENT`]).
//! Every call the sandboxed program makes reaches them through the bus proxy,
//! so the process that sent a call is the proxy: the program's file view is
//! that of the sandbox's first process, read from here ([`current`]).

use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Names the launch's private folder to the services its bus daemon starts.
pub const ENVIRONMENT: &str = "SEEDDESK_APP_SANDBOX";
/// The sandbox's identity, shown read-only at `/.flatpak-info` in the
/// sandbox and in its bus proxy.
pub const IDENTITY: &str = "flatpak-info";
/// Broker-owned permission marker. Neither the private directory nor
/// this file is mounted into the application.
pub const TRAY: &str = "tray";
pub const BUS_DIRECTORY: &str = "bus";
/// The bus daemon's `XDG_RUNTIME_DIR`. The document portal it starts mounts
/// its file system at `doc` below it.
pub const RUNTIME_DIRECTORY: &str = "runtime";
/// The sandbox's first process, as `<pid> <start ticks>`.
pub const PROCESS: &str = "sandbox-process";
/// The resolver configuration of a launch with internet access, bound
/// read-only at `/etc/resolv.conf` in its sandbox.
pub const RESOLVER: &str = "resolv.conf";
/// Sandbox DNS address forwarded to the host's resolver for internet-enabled launches.
/// No other host address, including loopback, is reachable from the sandbox.
pub const NAMESERVER: &str = "169.254.1.1";
/// Why the holder could not connect a sandbox with internet access to the
/// network, written for the broker to tell the person; the program was never
/// released.
pub const NETWORK_FAILURE: &str = "network-failure";
/// The longest reason kept: a line or two of what the network tool said.
pub const MAX_NETWORK_FAILURE_BYTES: usize = 512;
/// The longest `/.flatpak-info` read; real ones are a few hundred bytes.
pub const MAX_IDENTITY_BYTES: u64 = 64 * 1024;
/// The longest sandbox application id accepted, the D-Bus name bound.
pub const MAX_APPLICATION_ID_BYTES: usize = 255;
/// Prefix shared by every sandboxed repository application id.
pub const SANDBOX_APP_ID_PREFIX: &str = "org.seeddesk.app.";
const SANDBOX_APP_ID_HASH_DOMAIN: &[u8] = b"seeddesk-sandbox-app-id-v1\0";
const MAX_SANDBOX_SEGMENT_CHARS: usize = 64;
const PRIVATE_SUFFIX: &str = "-sandbox";
const MAX_PROCESS_BYTES: u64 = 64;

/// Derive a deterministic, collision-free Flatpak/D-Bus-compatible sandbox
/// application ID: `org.seeddesk.app.<sanitized_repo>.<sanitized_app>_<hash12>`.
#[must_use]
pub fn sandbox_flatpak_app_id(repository: &str, application_id: &str) -> String {
    let repo_segment = sanitize_dbus_segment(repository, 'r');
    let app_segment = sanitize_dbus_segment(application_id, 'a');
    let mut material = Vec::with_capacity(
        SANDBOX_APP_ID_HASH_DOMAIN.len() + repository.len() + 1 + application_id.len(),
    );
    material.extend_from_slice(SANDBOX_APP_ID_HASH_DOMAIN);
    material.extend_from_slice(repository.as_bytes());
    material.push(0);
    material.extend_from_slice(application_id.as_bytes());
    let digest = crate::digest::sha256(&material);
    let suffix = crate::digest::hex(&digest[..6]);
    format!("{SANDBOX_APP_ID_PREFIX}{repo_segment}.{app_segment}_{suffix}")
}

fn sanitize_dbus_segment(raw: &str, fallback_prefix: char) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SANDBOX_SEGMENT_CHARS) + 2);
    for byte in raw.bytes() {
        let mapped = match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'_' => char::from(byte),
            b'A'..=b'Z' => char::from(byte.to_ascii_lowercase()),
            _ => '_',
        };
        if out.is_empty() && mapped.is_ascii_digit() {
            out.push(fallback_prefix);
            out.push('_');
        }
        if out.len() >= MAX_SANDBOX_SEGMENT_CHARS {
            break;
        }
        out.push(mapped);
    }
    if out.is_empty() {
        out.push(fallback_prefix);
    }
    out
}

/// The private folder beside a launch's runtime folder.
#[must_use]
pub fn private_directory(runtime: &Path) -> Option<PathBuf> {
    let name = runtime.file_name()?.to_str()?;
    Some(runtime.with_file_name(format!("{name}{PRIVATE_SUFFIX}")))
}

/// Only inspect broker-owned siblings of launch directories. A writable
/// launch runtime must never be able to nominate a bus for the tray host.
pub fn tray_bus_directories(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let serial = name.to_str()?.strip_suffix(PRIVATE_SUFFIX)?;
            u64::from_str_radix(serial, 16).ok()?;
            let private = entry.path();
            (entry.file_type().ok()?.is_dir() && private.join(TRAY).is_file())
                .then(|| private.join(BUS_DIRECTORY))
        })
}

#[must_use]
pub fn identity_text(application_id: &str) -> String {
    format!("[Application]\nname={application_id}\n")
}

/// Build the internet-enabled sandbox resolv.conf with its own nameserver and the host's search
/// domains so local network names resolve as outside.
#[must_use]
pub fn resolver_text(host: &str) -> String {
    let mut text = format!("nameserver {NAMESERVER}\n");
    for line in host.lines().map(str::trim) {
        let mut words = line.split_whitespace();
        if matches!(words.next(), Some("search" | "domain"))
            && line.len() <= 256
            && line
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' ' || byte == b'\t')
        {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// A Flatpak-style application id: a dotted name of letters, digits, `_` and
/// `-`, inside the D-Bus name bound.
#[must_use]
pub fn valid_application_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_APPLICATION_ID_BYTES
        && value.contains('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// The one `name` in the `[Application]` group of a `/.flatpak-info`. Two
/// names, or one that is not an application id, name nothing.
#[must_use]
pub fn flatpak_application_id(info: &str) -> Option<String> {
    let mut section = "";
    let mut found = None;
    for raw in info.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(named) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = named.trim();
            continue;
        }
        if section != "Application" {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "name" {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let value = value.trim();
        if valid_application_id(value) {
            found = Some(value.to_owned());
        }
    }
    found
}

fn start_ticks(pid: u32) -> Option<u64> {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| crate::session_control::process_start_ticks(&stat).ok())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    read_bounded_file(file, limit).with_context(|| format!("read {}", path.display()))
}

fn read_bounded_file(mut file: fs::File, limit: u64) -> Result<Vec<u8>> {
    let opened = file.metadata()?;
    ensure!(
        opened.is_file() && opened.len() <= limit,
        "not a small regular file"
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "oversized");
    Ok(bytes)
}

/// What a process's `/.flatpak-info` says about the sandbox it runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxIdentity {
    pub application_id: String,
    /// True only if Flatpak's effective `[Context]` has one `shared` key naming `network` (refused
    /// shares are omitted).
    /// SeedDesk's own sandboxes write no `[Context]` and count as offline.
    pub network: bool,
}

/// Whether the `[Context]` of a `/.flatpak-info` shares the network: exactly
/// one `shared` key, whose `;`-separated list names `network`. No group, two
/// keys or anything else is no.
#[must_use]
pub fn flatpak_shares_network(info: &str) -> bool {
    let mut section = "";
    let mut shared = Vec::new();
    for raw in info.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(named) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = named.trim();
            continue;
        }
        if section != "Context" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "shared" {
                shared.push(value);
            }
        }
    }
    matches!(shared.as_slice(), [value] if value.split(';').any(|item| item.trim() == "network"))
}

#[must_use]
pub fn sandbox_identity(info: &str) -> Option<SandboxIdentity> {
    Some(SandboxIdentity {
        application_id: flatpak_application_id(info)?,
        network: flatpak_shares_network(info),
    })
}

/// Pins /proc/<pid>/root between two matching start_ticks reads to defeat PID reuse; ended or
/// reused PIDs error instead of returning None.
pub fn process_sandbox_identity(pid: u32) -> Result<Option<SandboxIdentity>> {
    use rustix::fs::{Mode, OFlags};
    ensure!(pid != 0, "the caller has no process identity");
    let before = start_ticks(pid).context("read the caller's process identity")?;
    let root = rustix::fs::open(
        format!("/proc/{pid}/root"),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .context("open the caller's root")?;
    ensure!(
        start_ticks(pid) == Some(before),
        "the caller ended while its root was opened"
    );
    let info = match rustix::fs::openat(
        &root,
        ".flatpak-info",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(info) => fs::File::from(info),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => {
            return Err(std::io::Error::from(error))
                .context("the caller has invalid sandbox metadata")
        }
    };
    let bytes = read_bounded_file(info, MAX_IDENTITY_BYTES)
        .context("read the caller's sandbox identity")?;
    let text = String::from_utf8(bytes).context("the caller's sandbox identity is not text")?;
    sandbox_identity(&text)
        .context("the caller has no valid sandbox application identity")
        .map(Some)
}

pub fn process_application_id(pid: u32) -> Result<Option<String>> {
    Ok(process_sandbox_identity(pid)?.map(|identity| identity.application_id))
}

/// One process by its PID and the start time that tells it from a later
/// process given the same PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxProcess {
    pub pid: u32,
    pub start_ticks: u64,
}

impl SandboxProcess {
    #[must_use]
    pub fn observe(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            start_ticks: start_ticks(pid)?,
        })
    }

    #[must_use]
    pub fn current(&self) -> bool {
        start_ticks(self.pid) == Some(self.start_ticks)
    }

    #[must_use]
    pub fn root(&self) -> PathBuf {
        PathBuf::from(format!("/proc/{}/root", self.pid))
    }
}

/// Records the sandbox's first process in the launch's private folder. A
/// launch records it once.
pub fn write_process(directory: &Path, process: SandboxProcess) -> Result<()> {
    let path = directory.join(PROCESS);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("record the sandbox process in {}", path.display()))?;
    file.write_all(format!("{} {}\n", process.pid, process.start_ticks).as_bytes())?;
    Ok(())
}

/// Plain, bounded text: printable characters and single spaces, cut at a
/// character boundary within [`MAX_NETWORK_FAILURE_BYTES`].
fn plain_reason(reason: &str) -> String {
    let mut plain = String::new();
    for word in reason.split_whitespace() {
        let word: String = word.chars().filter(|c| !c.is_control()).collect();
        if word.is_empty() {
            continue;
        }
        let needed = word.len() + usize::from(!plain.is_empty());
        if plain.len() + needed > MAX_NETWORK_FAILURE_BYTES {
            break;
        }
        if !plain.is_empty() {
            plain.push(' ');
        }
        plain.push_str(&word);
    }
    plain
}

/// Records why the sandbox's network could not be connected. A launch records
/// it once.
pub fn write_network_failure(directory: &Path, reason: &str) -> Result<()> {
    let path = directory.join(NETWORK_FAILURE);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("record the network failure in {}", path.display()))?;
    file.write_all(plain_reason(reason).as_bytes())?;
    Ok(())
}

#[must_use]
pub fn network_failure(directory: &Path) -> Option<String> {
    let bytes = read_bounded(
        &directory.join(NETWORK_FAILURE),
        MAX_NETWORK_FAILURE_BYTES as u64,
    )
    .ok()?;
    String::from_utf8(bytes)
        .ok()
        .map(|text| plain_reason(&text))
}

fn parse_process(text: &str) -> Option<SandboxProcess> {
    let (pid, start_ticks) = text.strip_suffix('\n')?.split_once(' ')?;
    Some(SandboxProcess {
        pid: pid.parse().ok().filter(|pid| *pid != 0)?,
        start_ticks: start_ticks.parse().ok()?,
    })
}

/// Requires `path` to be a real directory of this account that nobody else
/// may write.
fn private_folder(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect the sandbox launch folder {}", path.display()))?;
    // SAFETY: geteuid only reads this process's identity.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "the sandbox launch folder {} is not private",
        path.display()
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxLaunch {
    pub directory: PathBuf,
    pub application_id: String,
    /// The sandbox's first process, once the program inside has been started.
    pub process: Option<SandboxProcess>,
}

impl SandboxLaunch {
    pub fn read(directory: &Path) -> Result<Self> {
        ensure!(
            directory.is_absolute(),
            "the sandbox launch folder is not absolute"
        );
        private_folder(directory)?;
        let identity = read_bounded(&directory.join(IDENTITY), MAX_IDENTITY_BYTES)
            .context("read the sandbox identity")?;
        let application_id = std::str::from_utf8(&identity)
            .ok()
            .and_then(flatpak_application_id)
            .context("the sandbox identity names no application")?;
        let process = match read_bounded(&directory.join(PROCESS), MAX_PROCESS_BYTES) {
            Ok(bytes) => Some(
                std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(parse_process)
                    .context("the sandbox process record is invalid")?,
            ),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(error) => return Err(error).context("read the sandbox process record"),
        };
        Ok(Self {
            directory: directory.to_owned(),
            application_id,
            process,
        })
    }

    /// The running sandbox whose file view a call from inside it is read in.
    pub fn running_process(&self) -> Result<SandboxProcess> {
        let process = self
            .process
            .context("the sandboxed program has not started")?;
        ensure!(process.current(), "the sandboxed program has ended");
        Ok(process)
    }
}

/// The sandboxed launch whose bus started this service, or `None` for any
/// other launch's.
pub fn current() -> Result<Option<SandboxLaunch>> {
    let Some(directory) = std::env::var_os(ENVIRONMENT) else {
        return Ok(None);
    };
    SandboxLaunch::read(Path::new(&directory)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_private_folder_stands_beside_the_runtime_folder() {
        seeddesk_test_seal::seal_test!();
        assert_eq!(
            private_directory(Path::new("/run/seeddesk/launches/1f")),
            Some(PathBuf::from("/run/seeddesk/launches/1f-sandbox"))
        );
        assert_eq!(private_directory(Path::new("/")), None);
    }

    #[test]
    fn an_identity_names_one_valid_application() {
        seeddesk_test_seal::seal_test!();
        assert_eq!(
            flatpak_application_id(&identity_text("org.seeddesk.app.repo.notes_0a1b")).as_deref(),
            Some("org.seeddesk.app.repo.notes_0a1b")
        );
        assert_eq!(
            flatpak_application_id("[Application]\nname=not/a/name\n"),
            None
        );
        assert_eq!(
            flatpak_application_id("[Application]\nname=org.example.One\nname=org.example.Two\n"),
            None
        );
        assert_eq!(
            flatpak_application_id("[Runtime]\nname=org.example.One\n"),
            None
        );
    }

    #[test]
    fn a_launch_reads_its_identity_and_the_recorded_sandbox_process() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        seeddesk_atomic_file::write(
            directory.path().join(IDENTITY),
            identity_text("org.seeddesk.app.repo.notes_0a1b"),
        )
        .unwrap();
        let launch = SandboxLaunch::read(directory.path()).unwrap();
        assert_eq!(launch.application_id, "org.seeddesk.app.repo.notes_0a1b");
        assert_eq!(launch.process, None);
        assert!(launch.running_process().is_err());

        let own = SandboxProcess::observe(std::process::id()).unwrap();
        write_process(directory.path(), own).unwrap();
        assert!(write_process(directory.path(), own).is_err());
        let launch = SandboxLaunch::read(directory.path()).unwrap();
        assert_eq!(launch.running_process().unwrap(), own);

        let replaced = SandboxProcess {
            start_ticks: own.start_ticks + 1,
            ..own
        };
        assert!(!replaced.current());
    }

    #[test]
    fn a_folder_others_may_write_is_not_a_launch() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            directory.path().join(IDENTITY),
            identity_text("org.seeddesk.app.repo.notes_0a1b"),
        )
        .unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(SandboxLaunch::read(directory.path()).is_err());
    }

    #[test]
    fn a_process_without_flatpak_metadata_names_no_application() {
        seeddesk_test_seal::seal_test!();
        // The test runs on the host root, which carries no /.flatpak-info.
        assert_eq!(process_application_id(std::process::id()).unwrap(), None);
        assert!(process_application_id(0).is_err());
        assert_eq!(process_sandbox_identity(std::process::id()).unwrap(), None);
        assert!(process_sandbox_identity(0).is_err());
    }

    #[test]
    fn an_ended_process_is_not_read_as_outside_every_sandbox() {
        seeddesk_test_seal::seal_test!();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        // Reaped: its root no longer opens, which is not "no identity file".
        assert!(process_sandbox_identity(pid).is_err());
    }

    #[test]
    fn a_flatpak_identity_says_whether_it_shares_the_network() {
        seeddesk_test_seal::seal_test!();
        let identity = |context: &str| {
            sandbox_identity(&format!("[Application]\nname=org.example.App\n{context}"))
                .unwrap()
                .network
        };
        assert!(identity("[Context]\nshared=network;ipc;\n"));
        assert!(!identity("[Context]\nshared=ipc;\n"));
        assert!(!identity(""));
        assert!(!identity("[Context]\nshared=network;\nshared=network;\n"));
        assert!(!identity("[Context]\nshared=!network;\n"));
        assert!(!identity("[Runtime]\nshared=network;\n"));
        assert!(
            !sandbox_identity(&identity_text("org.seeddesk.app.repo.notes_0a1b"))
                .unwrap()
                .network
        );
    }

    #[test]
    fn a_sandbox_resolves_names_only_through_its_own_nameserver() {
        seeddesk_test_seal::seal_test!();
        let host = "# from the local stub\nnameserver 127.0.0.53\noptions edns0 trust-ad\nsearch home.arpa lan\n";
        assert_eq!(
            resolver_text(host),
            "nameserver 169.254.1.1\nsearch home.arpa lan\n"
        );
        assert_eq!(resolver_text(""), "nameserver 169.254.1.1\n");
    }

    #[test]
    fn a_network_failure_is_kept_as_bounded_plain_text() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(network_failure(directory.path()), None);
        write_network_failure(
            directory.path(),
            "Failed to open() /dev/net/tun:\tNo such file\u{7}\nor directory\n",
        )
        .unwrap();
        assert_eq!(
            network_failure(directory.path()).as_deref(),
            Some("Failed to open() /dev/net/tun: No such file or directory")
        );
        assert!(write_network_failure(directory.path(), "again").is_err());
        let long = "word ".repeat(400);
        let other = tempfile::tempdir().unwrap();
        write_network_failure(other.path(), &long).unwrap();
        assert!(network_failure(other.path()).unwrap().len() <= MAX_NETWORK_FAILURE_BYTES);
    }

    #[test]
    fn sandbox_flatpak_app_ids_are_deterministic_collision_free_and_dbus_valid() {
        seeddesk_test_seal::seal_test!();
        let first = sandbox_flatpak_app_id("ext-repo", "my-app");
        let second = sandbox_flatpak_app_id("ext_repo", "my_app");
        let repeat = sandbox_flatpak_app_id("ext-repo", "my-app");
        assert_eq!(first, repeat);
        assert_ne!(
            first, second,
            "distinct repo/app identifiers must never collide after sanitization"
        );
        for id in [&first, &second, &sandbox_flatpak_app_id("9repo", "1app")] {
            assert!(id.starts_with(SANDBOX_APP_ID_PREFIX), "{id}");
            assert!(id.len() <= MAX_APPLICATION_ID_BYTES, "{id}");
            assert!(valid_application_id(id), "{id}");
            for segment in id.split('.') {
                assert!(!segment.is_empty(), "{id}");
                let first_byte = segment.as_bytes()[0];
                assert!(
                    first_byte.is_ascii_lowercase() || first_byte == b'_',
                    "D-Bus segment {segment:?} in {id:?} cannot start with a digit"
                );
                assert!(
                    segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "invalid character in segment {segment:?}"
                );
            }
        }
    }
}
