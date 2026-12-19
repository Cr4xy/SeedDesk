//! Bounded records connecting applications' private session buses to the
//! broker-owned application inventory.
//!
//! Every application SeedDesk launches owns both its process tree and its
//! `XDG_RUNTIME_DIR`.  The portal and session-manager services activated on
//! that application's private bus publish only machine-readable inhibitor and
//! end-session state below that directory.  The broker resolves the directory
//! and the publishing process back to the launch it started; caller supplied
//! application names and reasons never cross this boundary.

use std::{
    ffi::CString,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const NOTIFY_SOCKET_ENV: &str = "SEEDDESK_SESSION_CONTROL_NOTIFY";
pub const NOTIFY_SOCKET_NAME: &str = "application-session-control";
pub const RECORD_DIRECTORY: &str = "seeddesk-session-control";
pub const COMMAND_RECORD: &str = "command.json";
const STATUS_RECORD: &str = "status.json";
const PORTAL_RECORD: &str = "portal.json";
const SESSION_MANAGER_RECORD: &str = "session-manager.json";
const RECORD_SCHEMA: u32 = 1;

pub const INHIBIT_LOGOUT: u32 = 1;
pub const INHIBIT_USER_SWITCH: u32 = 2;
pub const INHIBIT_SUSPEND: u32 = 4;
pub const INHIBIT_IDLE: u32 = 8;
pub const INHIBIT_AUTOMOUNT: u32 = 16;
pub const PORTAL_INHIBIT_FLAGS: u32 =
    INHIBIT_LOGOUT | INHIBIT_USER_SWITCH | INHIBIT_SUSPEND | INHIBIT_IDLE;
pub const SESSION_MANAGER_INHIBIT_FLAGS: u32 = PORTAL_INHIBIT_FLAGS | INHIBIT_AUTOMOUNT;

pub const MAX_SERVICE_INHIBITORS: usize = 64;
pub const MAX_END_SESSION_PARTICIPANTS: usize = 32;
pub const MAX_DBUS_CALLERS: usize = 32;
pub const MAX_DBUS_REQUESTS: usize = 64;
pub const MAX_REASON_BYTES: usize = 512;
pub const MAX_APPLICATION_LABEL_BYTES: usize = 256;
pub const MAX_WINDOW_IDENTIFIER_BYTES: usize = 256;
pub const MAX_HANDLE_TOKEN_BYTES: usize = 64;
pub const MAX_DBUS_OPTIONS: usize = 16;
pub const MAX_DBUS_SENDER_BYTES: usize = 255;
pub const MAX_SESSION_CONTROL_RECORD_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceKind {
    Portal,
    SessionManager,
}

impl ServiceKind {
    const fn record_name(self) -> &'static str {
        match self {
            Self::Portal => PORTAL_RECORD,
            Self::SessionManager => SESSION_MANAGER_RECORD,
        }
    }

    const fn allowed_flags(self) -> u32 {
        match self {
            Self::Portal => PORTAL_INHIBIT_FLAGS,
            Self::SessionManager => SESSION_MANAGER_INHIBIT_FLAGS,
        }
    }
}

pub const SERVICE_KINDS: [ServiceKind; 2] = [ServiceKind::Portal, ServiceKind::SessionManager];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndSessionPhase {
    Query,
    End,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantState {
    Registered,
    QueryPending,
    QueryApproved,
    QueryRejected,
    EndPending,
    EndApproved,
    EndRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedParticipant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction: Option<u64>,
    pub state: ParticipantState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedInhibitor {
    pub flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRecord {
    pub schema: u32,
    pub producer: ProcessIdentity,
    pub inhibitors: Vec<PublishedInhibitor>,
    pub participants: Vec<PublishedParticipant>,
}

impl ServiceRecord {
    pub fn for_current_process(
        inhibitors: Vec<PublishedInhibitor>,
        participants: Vec<PublishedParticipant>,
    ) -> Result<Self> {
        let pid = std::process::id();
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))
            .context("read the session service process identity")?;
        Ok(Self {
            schema: RECORD_SCHEMA,
            producer: ProcessIdentity {
                pid,
                start_ticks: process_start_ticks(&stat)?,
            },
            inhibitors,
            participants,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndSessionCommand {
    pub schema: u32,
    pub transaction: u64,
    pub phase: EndSessionPhase,
}

impl EndSessionCommand {
    #[must_use]
    pub const fn new(transaction: u64, phase: EndSessionPhase) -> Self {
        Self {
            schema: RECORD_SCHEMA,
            transaction,
            phase,
        }
    }
}

/// The broker's observed session state. It is separate from a shutdown
/// command: locking neither starts nor completes an end-session transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStatus {
    pub schema: u32,
    pub locked: bool,
}

impl SessionStatus {
    pub const fn new(locked: bool) -> Self {
        Self {
            schema: RECORD_SCHEMA,
            locked,
        }
    }
}

/// A private-bus service's one bounded publication. Removing it on drop makes
/// an orderly bus disappearance release every claim at once; the producer
/// identity lets the broker ignore the file after an unorderly exit too.
pub struct Publisher {
    record: PathBuf,
    staged: PathBuf,
    notify: Option<PathBuf>,
    layout: Option<crate::locations::RuntimeLocations>,
}

impl Publisher {
    pub fn runtime_directory(&self) -> &Path {
        self.record
            .parent()
            .and_then(Path::parent)
            .expect("a publisher belongs to a private runtime directory")
    }

    pub fn from_environment(kind: ServiceKind) -> Result<Self> {
        let runtime = PathBuf::from(
            std::env::var_os("XDG_RUNTIME_DIR")
                .context("XDG_RUNTIME_DIR is missing from the private session bus")?,
        );
        let layout = crate::locations::RuntimeLocations::from_session()?;
        let notify = std::env::var_os(NOTIFY_SOCKET_ENV).map(PathBuf::from);
        anyhow::ensure!(
            notify.as_deref()
                == Some(
                    layout
                        .runtime_directory()
                        .join(NOTIFY_SOCKET_NAME)
                        .as_path()
                ),
            "the session-control endpoint disagrees with the session layout"
        );
        let mut publisher = Self::at(&runtime, kind, notify)?;
        publisher.layout = Some(layout);
        Ok(publisher)
    }

    pub fn at(runtime: &Path, kind: ServiceKind, notify: Option<PathBuf>) -> Result<Self> {
        let directory = runtime.join(RECORD_DIRECTORY);
        fs::create_dir_all(&directory).context("prepare private session-control records")?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .context("restrict private session-control records")?;
        let record = directory.join(kind.record_name());
        let staged = directory.join(format!("{}.staged", kind.record_name()));
        Ok(Self {
            record,
            staged,
            notify,
            layout: None,
        })
    }

    pub fn publish(&self, record: &ServiceRecord, kind: ServiceKind) -> Result<()> {
        validate_service_record(record, kind)?;
        let encoded = serde_json::to_vec(record).context("encode private session-control state")?;
        if encoded.len() > MAX_SESSION_CONTROL_RECORD_BYTES {
            bail!("private session-control state exceeds its byte limit");
        }
        let _ = fs::remove_file(&self.staged);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.staged)
            .context("stage private session-control state")?;
        file.write_all(&encoded)
            .context("write private session-control state")?;
        drop(file);
        fs::rename(&self.staged, &self.record).context("publish private session-control state")?;
        self.notify()
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(&self.staged);
        match fs::remove_file(&self.record) {
            Ok(()) => {
                if let Err(error) = self.notify() {
                    eprintln!("SeedDesk session control could not notify its broker: {error:#}");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                if let Err(error) = self.notify() {
                    eprintln!("SeedDesk session control could not notify its broker: {error:#}");
                }
            }
        }
    }

    fn notify(&self) -> Result<()> {
        // The connection itself is the notification. Authenticate the broker
        // through the shared receipt/credential verifier.
        if let (Some(_), Some(layout)) = (&self.notify, &self.layout) {
            let stream = crate::unix_socket::connect_broker(layout, NOTIFY_SOCKET_NAME, None)?;
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.clear();
    }
}

pub fn validate_service_record(record: &ServiceRecord, kind: ServiceKind) -> Result<()> {
    if record.schema != RECORD_SCHEMA
        || record.producer.pid == 0
        || record.producer.start_ticks == 0
    {
        bail!("private session-control record identity is invalid");
    }
    if record.inhibitors.len() > MAX_SERVICE_INHIBITORS
        || record.participants.len() > MAX_END_SESSION_PARTICIPANTS
    {
        bail!("private session-control record exceeds its item limit");
    }
    if record
        .inhibitors
        .iter()
        .any(|inhibitor| inhibitor.flags == 0 || inhibitor.flags & !kind.allowed_flags() != 0)
    {
        bail!("private session-control record contains invalid inhibitor flags");
    }
    if record.participants.iter().any(|participant| {
        let active = !matches!(participant.state, ParticipantState::Registered);
        active != participant.transaction.is_some()
    }) {
        bail!("private session-control participant has inconsistent transaction state");
    }
    Ok(())
}

pub fn read_service_record(runtime: &Path, kind: ServiceKind) -> Result<Option<ServiceRecord>> {
    let Some(directory) = open_record_directory(runtime)? else {
        return Ok(None);
    };
    read_bounded_json_at(
        &directory,
        kind.record_name(),
        MAX_SESSION_CONTROL_RECORD_BYTES,
    )?
    .map(|record| {
        validate_service_record(&record, kind)?;
        Ok(record)
    })
    .transpose()
}

pub fn read_end_session_command(runtime: &Path) -> Result<Option<EndSessionCommand>> {
    let Some(directory) = open_record_directory(runtime)? else {
        return Ok(None);
    };
    let command: Option<EndSessionCommand> =
        read_bounded_json_at(&directory, COMMAND_RECORD, MAX_SESSION_CONTROL_RECORD_BYTES)?;
    if command
        .as_ref()
        .is_some_and(|command| command.schema != RECORD_SCHEMA || command.transaction == 0)
    {
        bail!("private end-session command is invalid");
    }
    Ok(command)
}

pub fn write_end_session_command(runtime: &Path, command: EndSessionCommand) -> Result<()> {
    if command.schema != RECORD_SCHEMA || command.transaction == 0 {
        bail!("end-session command is invalid");
    }
    write_broker_record(runtime, COMMAND_RECORD, &command)
}

pub fn read_session_status(runtime: &Path) -> Result<Option<SessionStatus>> {
    let Some(directory) = open_record_directory(runtime)? else {
        return Ok(None);
    };
    let status: Option<SessionStatus> =
        read_bounded_json_at(&directory, STATUS_RECORD, MAX_SESSION_CONTROL_RECORD_BYTES)?;
    if status.is_some_and(|status| status.schema != RECORD_SCHEMA) {
        bail!("private session status is invalid");
    }
    Ok(status)
}

pub fn write_session_status(runtime: &Path, status: SessionStatus) -> Result<()> {
    if status.schema != RECORD_SCHEMA {
        bail!("session status is invalid");
    }
    // Notifications can repeat without adding disk writes or monitor events.
    if read_session_status(runtime).ok().flatten() == Some(status) {
        return Ok(());
    }
    write_broker_record(runtime, STATUS_RECORD, &status)
}

fn write_broker_record(runtime: &Path, name: &str, record: &impl Serialize) -> Result<()> {
    // Broker owns this write while the launch owns runtime; anchor all operations to non-symlink
    // dirfds so an application can make its own command unreadable but never redirect a broker
    // write outside its runtime.
    let runtime_directory = open_directory(runtime)
        .with_context(|| format!("open application runtime {}", runtime.display()))?;
    let owner = runtime_directory
        .metadata()
        .context("inspect application runtime owner")?;
    let record_name = c_string(RECORD_DIRECTORY)?;
    let mkdir_result =
        unsafe { libc::mkdirat(runtime_directory.as_raw_fd(), record_name.as_ptr(), 0o700) };
    let created = if mkdir_result == 0 {
        true
    } else {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            false
        } else {
            return Err(error).context("create end-session record directory");
        }
    };
    let directory = open_directory_at(&runtime_directory, RECORD_DIRECTORY)
        .context("open end-session record directory")?;
    if created && unsafe { libc::fchown(directory.as_raw_fd(), owner.uid(), owner.gid()) } != 0 {
        return Err(io::Error::last_os_error())
            .context("assign end-session record directory to the application");
    }
    let staged_name = format!("{name}.staged");
    unlink_file_at(&directory, &staged_name)?;
    let encoded = serde_json::to_vec(record).context("encode private session-control record")?;
    let mut file = create_file_at(&directory, &staged_name, 0o644)
        .context("stage private end-session command")?;
    file.write_all(&encoded)
        .context("write private end-session command")?;
    drop(file);
    rename_at(&directory, &staged_name, name).context("publish private end-session command")
}

fn c_string(value: impl AsRef<std::ffi::OsStr>) -> Result<CString> {
    CString::new(value.as_ref().as_bytes()).context("session-control path contains a NUL byte")
}

fn open_directory(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn open_directory_at(parent: &fs::File, name: &str) -> io::Result<fs::File> {
    let name = CString::new(name).expect("static session-control name contains no NUL");
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `openat` returned a new owned descriptor.
        Ok(unsafe { fs::File::from_raw_fd(descriptor) })
    }
}

fn open_record_directory(runtime: &Path) -> Result<Option<fs::File>> {
    let runtime = match open_directory(runtime) {
        Ok(runtime) => runtime,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open private application runtime"),
    };
    match open_directory_at(&runtime, RECORD_DIRECTORY) {
        Ok(directory) => Ok(Some(directory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("open private session-control record directory"),
    }
}

fn create_file_at(parent: &fs::File, name: &str, mode: libc::mode_t) -> io::Result<fs::File> {
    let name = CString::new(name).expect("bounded session-control name contains no NUL");
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `openat` returned a new owned descriptor.
        Ok(unsafe { fs::File::from_raw_fd(descriptor) })
    }
}

fn unlink_file_at(parent: &fs::File, name: &str) -> Result<()> {
    let name = CString::new(name).expect("bounded session-control name contains no NUL");
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error).context("remove staged session-control file")
    }
}

fn rename_at(parent: &fs::File, from: &str, to: &str) -> io::Result<()> {
    let from = CString::new(from).expect("bounded session-control name contains no NUL");
    let to = CString::new(to).expect("static session-control name contains no NUL");
    if unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn read_bounded_json_at<T: for<'de> Deserialize<'de>>(
    directory: &fs::File,
    name: &str,
    limit: usize,
) -> Result<Option<T>> {
    let name = CString::new(name).expect("static session-control name contains no NUL");
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("open private session-control state");
    }
    // SAFETY: `openat` returned a new owned descriptor.
    let mut file = unsafe { fs::File::from_raw_fd(descriptor) };
    let metadata = file
        .metadata()
        .context("inspect private session-control state")?;
    if !metadata.file_type().is_file() || metadata.len() > limit as u64 {
        bail!("private session-control state is not a bounded regular file");
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    Read::by_ref(&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read private session-control state")?;
    if bytes.len() > limit {
        bail!("private session-control state exceeds its byte limit");
    }
    serde_json::from_slice(&bytes)
        .context("decode private session-control state")
        .map(Some)
}

pub fn process_start_ticks(stat: &str) -> Result<u64> {
    let (_, fields) = stat
        .rsplit_once(')')
        .context("process stat has no command boundary")?;
    // After the command, fields begin with state (field 3). Start time is
    // field 22, therefore index 19 in this suffix.
    fields
        .split_whitespace()
        .nth(19)
        .context("process stat has no start time")?
        .parse::<u64>()
        .context("process stat start time is not an unsigned integer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishers_notify_the_selected_broker_and_refuse_an_invalid_account_receipt() {
        seeddesk_test_seal::seal_test!();
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let account = crate::locations::RuntimeLocations::test_account(
            unsafe { libc::geteuid() },
            home.path(),
        );
        crate::runtime_installation::prepare_session_socket_directory(&account).unwrap();
        let layout = account;
        fs::create_dir_all(layout.runtime_directory()).unwrap();
        let listener =
            UnixListener::bind(layout.runtime_directory().join(NOTIFY_SOCKET_NAME)).unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let mut publisher = Publisher::at(
            runtime.path(),
            ServiceKind::Portal,
            Some(layout.runtime_directory().join(NOTIFY_SOCKET_NAME)),
        )
        .unwrap();
        publisher.layout = Some(layout.clone());
        let record = ServiceRecord {
            schema: RECORD_SCHEMA,
            producer: ProcessIdentity {
                pid: 1,
                start_ticks: 1,
            },
            inhibitors: Vec::new(),
            participants: Vec::new(),
        };
        publisher.publish(&record, ServiceKind::Portal).unwrap();
        listener
            .accept()
            .unwrap()
            .0
            .shutdown(std::net::Shutdown::Both)
            .unwrap();
        assert_eq!(
            read_service_record(runtime.path(), ServiceKind::Portal).unwrap(),
            Some(record.clone())
        );
        let receipt = layout.private_root().join("socket-directory-v1.json");
        fs::set_permissions(&receipt, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(publisher.publish(&record, ServiceKind::Portal).is_err());
        listener
            .accept()
            .unwrap()
            .0
            .shutdown(std::net::Shutdown::Both)
            .unwrap();
        fs::set_permissions(receipt, fs::Permissions::from_mode(0o600)).unwrap();
        publisher.clear();
        listener
            .accept()
            .unwrap()
            .0
            .shutdown(std::net::Shutdown::Both)
            .unwrap();
    }

    #[test]
    fn malformed_and_oversized_records_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let record_directory = directory.path().join(RECORD_DIRECTORY);
        fs::create_dir(&record_directory).unwrap();
        let path = record_directory.join(PORTAL_RECORD);
        seeddesk_atomic_file::write(&path, b"not json").unwrap();
        assert!(read_service_record(directory.path(), ServiceKind::Portal).is_err());
        seeddesk_atomic_file::write(&path, vec![b'x'; MAX_SESSION_CONTROL_RECORD_BYTES + 1])
            .unwrap();
        assert!(read_service_record(directory.path(), ServiceKind::Portal).is_err());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("elsewhere", &path).unwrap();
        assert!(read_service_record(directory.path(), ServiceKind::Portal).is_err());
        fs::remove_file(&path).unwrap();
        let path_name = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path_name.as_ptr(), 0o600) }, 0);
        assert!(
            read_service_record(directory.path(), ServiceKind::Portal).is_err(),
            "a FIFO is rejected without blocking the broker"
        );
    }

    #[test]
    fn broker_commands_cannot_follow_an_application_controlled_directory_symlink() {
        let runtime = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), runtime.path().join(RECORD_DIRECTORY)).unwrap();
        assert!(write_end_session_command(
            runtime.path(),
            EndSessionCommand::new(7, EndSessionPhase::Query),
        )
        .is_err());
        assert!(
            !outside.path().join(COMMAND_RECORD).exists(),
            "the broker must never write through the application's symlink"
        );

        fs::remove_file(runtime.path().join(RECORD_DIRECTORY)).unwrap();
        let command = EndSessionCommand::new(9, EndSessionPhase::End);
        write_end_session_command(runtime.path(), command).unwrap();
        assert_eq!(
            read_end_session_command(runtime.path()).unwrap(),
            Some(command)
        );
    }

    #[test]
    fn records_bound_flags_items_and_participant_state() {
        let producer = ProcessIdentity {
            pid: 1,
            start_ticks: 1,
        };
        let mut record = ServiceRecord {
            schema: RECORD_SCHEMA,
            producer,
            inhibitors: vec![PublishedInhibitor {
                flags: INHIBIT_LOGOUT,
            }],
            participants: Vec::new(),
        };
        assert!(validate_service_record(&record, ServiceKind::Portal).is_ok());
        record.inhibitors[0].flags = INHIBIT_AUTOMOUNT;
        assert!(validate_service_record(&record, ServiceKind::Portal).is_err());
        record.inhibitors[0].flags = INHIBIT_LOGOUT;
        record.participants.push(PublishedParticipant {
            transaction: None,
            state: ParticipantState::QueryPending,
        });
        assert!(validate_service_record(&record, ServiceKind::SessionManager).is_err());
        record.participants[0].transaction = Some(7);
        assert!(validate_service_record(&record, ServiceKind::SessionManager).is_ok());
        assert!(validate_service_record(&record, ServiceKind::Portal).is_ok());
    }

    #[test]
    fn session_status_announces_actual_changes_once_and_cannot_follow_directory_symlinks() {
        let runtime = tempfile::tempdir().unwrap();
        let _publisher = Publisher::at(runtime.path(), ServiceKind::Portal, None).unwrap();
        let changes = seeddesk_wait::Changes::of(&runtime.path().join(RECORD_DIRECTORY)).unwrap();
        assert_eq!(read_session_status(runtime.path()).unwrap(), None);
        write_session_status(runtime.path(), SessionStatus::new(false)).unwrap();
        assert_eq!(
            read_session_status(runtime.path()).unwrap(),
            Some(SessionStatus::new(false))
        );
        assert!(seeddesk_wait::ready(
            &changes,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        changes.forget().unwrap();
        write_session_status(runtime.path(), SessionStatus::new(false)).unwrap();
        assert!(!seeddesk_wait::ready(
            &changes,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        write_session_status(runtime.path(), SessionStatus::new(true)).unwrap();
        assert_eq!(
            read_session_status(runtime.path()).unwrap(),
            Some(SessionStatus::new(true))
        );
        assert!(seeddesk_wait::ready(
            &changes,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        let redirected = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), redirected.path().join(RECORD_DIRECTORY))
            .unwrap();
        assert!(write_session_status(redirected.path(), SessionStatus::new(true)).is_err());
        assert!(!outside.path().join(STATUS_RECORD).exists());
    }

    #[test]
    fn process_identity_parser_ignores_parentheses_in_the_command() {
        let prefix = "12 (a command ) with spaces) S ";
        let mut fields = vec!["1"; 18];
        fields.push("9876");
        fields.extend(["0", "0"]);
        let stat = format!("{prefix}{}", fields.join(" "));
        assert_eq!(process_start_ticks(&stat).unwrap(), 9876);
    }
}
