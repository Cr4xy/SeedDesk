//! Owned OBEX launch/storage support, used only on the retained worker.
//!
//! Preparing storage is not receive readiness. Checked exchange admission binds
//! exact native children, fixed executable policy, namespaces/DAC and local
//! profile registration before minting a route. Provider opens and radio
//! interoperability remain per-operation observations under the adopted contract.
//! Received data is never recursively removed by shutdown or Drop.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt},
        },
    },
    path::{Component, Path, PathBuf},
    process::{ChildStderr, ChildStdout, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
};

use rustix::fs::{
    fchmod, mkdirat, openat, openat2, statat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags,
    ResolveFlags, CWD,
};
use seeddesk_app_services::{
    dbus,
    obex_protocol::{
        Destination, IncomingOffer, ProfileFinalization, ProviderId, ProviderSettlement, RequestId,
        StageId, TransferId,
    },
    owned_work, wait,
};
use seeddesk_app_storage::{
    lock::HeldLock,
    owned_child::{CommandSpec, OwnedChild},
};

use super::{
    diagnostic::{verify_account_and_namespaces, ProcessProbe},
    ServiceBinding,
};

const BUS_EXECUTABLE: &str = "/usr/bin/dbus-daemon";
/// Distro obexd paths in preference order: Debian/Ubuntu/Fedora (/usr/libexec) then Arch
/// (/usr/lib).
const OBEX_EXECUTABLES: [&str; 2] = ["/usr/libexec/bluetooth/obexd", "/usr/lib/bluetooth/obexd"];
const ROOT: &str = "root";
const STAGING: &str = "staging";
const PAYLOAD: &str = "payload";

/// A fixed installed image, held readable for its file-capability query and
/// post-exec identity comparison. Trusted root may update the installation;
/// this does not claim to exclude concurrent root replacement of its path.
struct InstalledImage {
    file: File,
    executable: &'static str,
}

impl InstalledImage {
    /// The first installed obexd candidate. A candidate that exists but fails
    /// the installed-image checks refuses; it never falls through to the next.
    fn open_provider() -> io::Result<Self> {
        first_installed(&OBEX_EXECUTABLES, Self::open)
    }

    fn open(executable: &'static str) -> io::Result<Self> {
        if executable != BUS_EXECUTABLE && !OBEX_EXECUTABLES.contains(&executable) {
            return Err(refused(
                "The native executable is not an installed OBEX dependency.",
            ));
        }
        let path = Path::new(executable);
        let mut parent = absolute_directory(Path::new("/"))?;
        for component in path.parent().expect("fixed absolute image").components() {
            if let Component::Normal(name) = component {
                installed_parent(&parent.metadata()?)?;
                parent = directory_at(&parent, name)?;
            }
        }
        installed_parent(&parent.metadata()?)?;
        let file: File = openat2(
            &parent,
            path.file_name().expect("fixed image leaf"),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )?
        .into();
        let metadata = file.metadata()?;
        installed_image_mode(metadata.is_file(), metadata.uid(), metadata.mode())?;
        no_file_capabilities(rustix::fs::fgetxattr_query(&file, "security.capability"))?;
        Ok(Self { file, executable })
    }

    /// Worker only, with the exact native child already installed in its
    /// owner. The pre-exec policy supplies OwnedChild's unchanged-credential
    /// foreground-exec precondition; these postchecks remain necessary.
    fn verify_child(&self, child: &mut OwnedChild) -> io::Result<()> {
        if child.try_wait()?.is_some() {
            return Err(refused("An owned native process exited during admission."));
        }
        let helper = ProcessProbe::open(std::process::id())?;
        let process = ProcessProbe::open(child.id())?;
        verify_account_and_namespaces(&helper, &process).map_err(|reason| refused(&reason))?;
        let image = self.file.metadata()?;
        if process.executable_identity()? != (image.dev(), image.ino()) {
            return Err(refused(
                "The retained child does not run its checked installed image.",
            ));
        }
        // Observing labels never grants file access. Actual provider opens
        // still succeed or refuse in the deliberate transfer operation.
        helper.security_label()?;
        process.security_label()?;
        helper.verify_current()?;
        process.verify_current()?;
        if child.try_wait()?.is_some() {
            return Err(refused(
                "The inspected native child exited during admission.",
            ));
        }
        Ok(())
    }
}

/// Opens the first candidate that exists. Only absence moves on to the next;
/// every other outcome, including a refusal, is the answer.
fn first_installed<T>(
    candidates: &[&'static str],
    mut open: impl FnMut(&'static str) -> io::Result<T>,
) -> io::Result<T> {
    for &candidate in candidates {
        match open(candidate) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => return result,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Bluetooth file transfer needs BlueZ's file transfer service, which is not installed. Install the bluez-obex package (bluez-obexd on Ubuntu and Fedora), then try again.",
    ))
}

fn installed_parent(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(refused(
            "An installed executable parent is writable outside trusted root.",
        ));
    }
    Ok(())
}

fn installed_image_mode(regular: bool, uid: u32, mode: u32) -> io::Result<()> {
    if !regular || uid != 0 || mode & 0o022 != 0 || mode & (Mode::SUID | Mode::SGID).bits() != 0 {
        return Err(refused("The installed executable must be a root-owned regular image without writable or set-id permissions."));
    }
    Ok(())
}

fn no_file_capabilities(result: rustix::io::Result<usize>) -> io::Result<()> {
    match result {
        Err(rustix::io::Errno::NODATA) => Ok(()),
        // Even a zero-length attribute is not an absence receipt. Unsupported
        // or unreadable xattrs refuse instead of assuming unchanged privilege.
        _ => Err(refused(
            "The installed image has file capabilities or their absence cannot be verified.",
        )),
    }
}

/// Only the two fixed foreground executables below are prepared here. Keeping
/// their launch data separate lets fixtures inspect it without executing it.
struct NativeLaunch {
    executable: &'static str,
    arguments: Vec<OsString>,
    environment: Vec<(&'static str, OsString)>,
    stdout_pipe: bool,
    stderr_pipe: bool,
}

#[derive(Default)]
struct UnadmittedReservations {
    // The io::Error owns the shared typed ReservationFailure and its actual
    // optional descriptors/identities. A displayed path is not its authority.
    failures: Vec<io::Error>,
    stages: Vec<seeddesk_atomic_file::NewFile>,
}

impl UnadmittedReservations {
    /// Worker only, after these exact reservations have no external writer.
    /// Shared typed failures retain their original capabilities on refusal.
    fn cleanup(&mut self) -> io::Result<()> {
        let mut first_error = None;
        self.stages.retain_mut(|stage| match stage.discard() {
            Ok(()) => false,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                true
            }
        });
        self.failures.retain_mut(|error| {
            match cleanup_reservation_failure(
                error,
                "An unknown retained reservation failure has no cleanup receipt.",
            ) {
                Ok(()) => false,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    true
                }
            }
        });
        first_error.map_or(Ok(()), Err)
    }
}

impl NativeLaunch {
    fn command(self) -> io::Result<CommandSpec> {
        let mut command = CommandSpec::new(self.executable)?;
        command
            .env_clear()
            .env("LANG", "C")
            .args(self.arguments)
            .stdout(if self.stdout_pipe {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(if self.stderr_pipe {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .env_remove("DBUS_STARTER_ADDRESS")
            .env_remove("DBUS_STARTER_BUS_TYPE");
        for (key, value) in self.environment {
            command.env(key, value);
        }
        Ok(command)
    }
}

pub(super) fn is_reservation_failure(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.is::<seeddesk_atomic_file::ReservationFailure>())
}

pub(super) fn cleanup_reservation_failure(error: &mut io::Error, missing: &str) -> io::Result<()> {
    error
        .get_mut()
        .and_then(|source| source.downcast_mut::<seeddesk_atomic_file::ReservationFailure>())
        .ok_or_else(|| refused(missing))?
        .cleanup_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl From<seeddesk_atomic_file::FileIdentity> for FileIdentity {
    fn from(identity: seeddesk_atomic_file::FileIdentity) -> Self {
        Self {
            device: identity.device,
            inode: identity.inode,
        }
    }
}

impl FileIdentity {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    fn at(self, parent: &File, name: &OsStr) -> io::Result<()> {
        let metadata = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if self.device == metadata.st_dev && self.inode == metadata.st_ino {
            Ok(())
        } else {
            Err(refused("The owned Bluetooth storage entry changed."))
        }
    }

    /// Positive retirement of this held object, not absence of a remembered
    /// pathname. Ordinary private namespace checks still precede deletion;
    /// this does not claim exclusion of hostile concurrent same-account code.
    pub(super) fn retired(self, file: &File, kind: FileType) -> io::Result<()> {
        if self.held(file, kind)?.nlink() != 0 {
            return Err(refused(
                "The held Bluetooth storage object has no matching retirement receipt.",
            ));
        }
        Ok(())
    }

    fn held(self, file: &File, kind: FileType) -> io::Result<Metadata> {
        let metadata = file.metadata()?;
        let matches_kind = match kind {
            FileType::RegularFile => metadata.is_file(),
            FileType::Directory => metadata.is_dir(),
            FileType::Socket => metadata.file_type().is_socket(),
            _ => false,
        };
        if Self::of(&metadata) != self || !matches_kind {
            return Err(refused(
                "The held Bluetooth storage object has no matching retirement receipt.",
            ));
        }
        Ok(metadata)
    }
}

/// An observation made with this helper's credentials, not obexd's label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GuardObservation {
    pub root: FileIdentity,
    pub uid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProfileReadiness {
    Pending,
    Registered {
        bluez: ServiceBinding,
    },
    #[cfg(test)]
    Collision {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EvidenceGap {
    AbruptHelperDeathFence,
    ProviderNamespaceAndDac,
    ProviderTimeoutGuard,
    ProfileRegistration,
    ProviderCleanup,
}

const EVIDENCE_GAPS: &[EvidenceGap] = &[
    EvidenceGap::AbruptHelperDeathFence,
    EvidenceGap::ProviderNamespaceAndDac,
    EvidenceGap::ProviderTimeoutGuard,
    EvidenceGap::ProfileRegistration,
    EvidenceGap::ProviderCleanup,
];

/// Missing checked launch facts. Radio interoperability and source alias open
/// success are per-operation observations, not permanent admission blockers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReceiveUnavailable {
    pub provider: Option<ProviderId>,
    pub profile: ProfileReadiness,
    pub missing_evidence: &'static [EvidenceGap],
}

struct RouteGuard {
    launch: RequestId,
    active: AtomicBool,
    workers: AtomicUsize,
}

/// Constructible only by this owned-launch boundary after its evidence gaps
/// are resolved. A copied address or an arbitrary account bus is not a route.
#[derive(Clone)]
pub(super) struct OwnedRoute {
    guard: Arc<RouteGuard>,
    socket: PathBuf,
    provider: ProviderId,
    bus_id: String,
}

impl OwnedRoute {
    /// A retained finite worker may bootstrap only this sealed route. Both
    /// bus GUID and unique owner are checked; no name activation is used.
    pub(super) fn connect_worker(&self) -> Result<dbus::Connection, String> {
        self.socket().map_err(|error| error.to_string())?;
        self.guard.workers.fetch_add(1, Ordering::AcqRel);
        struct Permit(Arc<RouteGuard>);
        impl Drop for Permit {
            fn drop(&mut self) {
                self.0.workers.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _permit = Permit(Arc::clone(&self.guard));
        let socket = self.socket().map_err(|error| error.to_string())?;
        let budget = std::time::Duration::from_secs(5);
        let mut connection = dbus::Connection::connect_with_timeout(socket, budget)
            .map_err(|error| error.to_string())?;
        verify_bus_identity(
            &mut connection,
            "org.bluez.obex",
            &self.bus_id,
            &self.provider.unique_owner,
            budget,
            "The retained OBEX route's bus or provider identity changed.",
            || self.socket().map(|_| ()).map_err(|error| error.to_string()),
        )?;
        Ok(connection)
    }
    pub(super) fn socket(&self) -> io::Result<&Path> {
        if !self.guard.active.load(Ordering::Acquire) {
            return Err(refused("The owned Bluetooth route has ended."));
        }
        Ok(&self.socket)
    }

    pub(super) fn provider(&self) -> &ProviderId {
        &self.provider
    }

    pub(super) fn launch(&self) -> RequestId {
        self.guard.launch
    }
}

/// Owns a private 0500 root containing only a writable staging directory.
pub(super) struct GuardRoot {
    file: File,
    staging: File,
    identity: FileIdentity,
    staging_identity: FileIdentity,
    path: PathBuf,
    uid: u32,
}

impl GuardRoot {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            staging: self.staging.try_clone()?,
            identity: self.identity,
            staging_identity: self.staging_identity,
            path: self.path.clone(),
            uid: self.uid,
        })
    }

    fn verify(&self, scope: &File) -> io::Result<()> {
        self.identity.at(scope, OsStr::new(ROOT))?;
        let visible = absolute_directory(&self.path)?;
        if FileIdentity::of(&visible.metadata()?) != self.identity {
            return Err(refused("The Bluetooth provider root moved or changed."));
        }
        private_directory(&self.file, self.uid, 0o500)?;
        private_directory(&self.staging, self.uid, 0o700)?;
        self.staging_identity.at(&self.file, OsStr::new(STAGING))?;
        for entry in Dir::read_from(&self.file)? {
            let entry = entry?;
            match entry.file_name().to_bytes() {
                b"." | b".." => {}
                b"staging" => {}
                _ => return Err(refused("The Bluetooth root contains an unexpected entry.")),
            }
        }
        Ok(())
    }

    /// Exercise obexd's default create/truncate shapes, without running it.
    /// Success proves only this account's current filesystem behavior.
    fn probe(&self, scope: &File) -> io::Result<GuardObservation> {
        self.verify(scope)?;
        match openat(
            &self.file,
            "unapproved-default-name",
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        ) {
            Err(rustix::io::Errno::ACCESS) => {}
            Err(error) => return Err(error.into()),
            Ok(file) => {
                drop(file);
                let _ = unlinkat(&self.file, "unapproved-default-name", AtFlags::empty());
                return Err(refused(
                    "The Bluetooth root permits unapproved file creation.",
                ));
            }
        }
        match openat(
            &self.file,
            STAGING,
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        ) {
            Err(rustix::io::Errno::ISDIR | rustix::io::Errno::ACCESS) => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(refused("The Bluetooth staging directory can be truncated.")),
        }
        let writable = openat(
            &self.staging,
            "guard-probe",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?;
        drop(writable);
        unlinkat(&self.staging, "guard-probe", AtFlags::empty())?;
        self.verify(scope)?;
        Ok(GuardObservation {
            root: self.identity,
            uid: self.uid,
        })
    }

    fn stage(
        &self,
        scope: &File,
        launch: RequestId,
        offer: &IncomingOffer,
        retained: &RefCell<UnadmittedReservations>,
    ) -> io::Result<ReceiveStage> {
        self.verify(scope)?;
        if !offer.transfer.valid() || !offer.consent.valid() || offer.authorization_serial == 0 {
            return Err(refused(
                "The Bluetooth receive attempt has no exact identity.",
            ));
        }
        // Reuse the shared publisher's exclusive reservation and typed early
        // failure ownership. Nothing has been authorized at this point.
        let parent = self.staging.try_clone()?;
        let publisher =
            seeddesk_atomic_file::PublishDirectory::from_file(self.staging.try_clone()?)?;
        let mut reservation = match publisher.stage() {
            Ok(reservation) => reservation,
            Err(error) => {
                let kind = error.kind();
                let description = error.to_string();
                if is_reservation_failure(&error) {
                    retained.borrow_mut().failures.push(error);
                    return Err(io::Error::new(kind, format!("{description}; the owned provider retains the reservation capabilities.")));
                }
                return Err(error);
            }
        };
        let prepared: io::Result<ReceiveStage> = (|| {
            let name = reservation
                .stage_directory_name()
                .to_str()
                .ok_or_else(|| refused("The private stage name cannot be represented."))?
                .to_owned();
            Ok(ReceiveStage {
                launch,
                offer: offer.clone(),
                identity: reservation.file_identity().into(),
                path: self
                    .path
                    .join(STAGING)
                    .join(&name)
                    .join(reservation.staged_name()),
                directory_identity: reservation.stage_identity().into(),
                parent,
                directory: reservation.stage_directory().try_clone()?,
                file: reservation.file().try_clone()?,
                name,
                ticket: None,
            })
        })();
        if let Err(error) = prepared {
            if let Err(cleanup) = reservation.discard() {
                retained.borrow_mut().stages.push(reservation);
                return Err(io::Error::new(error.kind(), format!("{error}; reservation cleanup unfinished: {cleanup}; the owned provider retains its capabilities.")));
            }
            return Err(error);
        }
        prepared
    }

    /// Only an empty scaffold may be removed. No received data is walked.
    fn remove_empty(&self, scope: &File) -> io::Result<()> {
        self.remove_empty_with(scope, unlink_os)
    }

    fn remove_empty_with(
        &self,
        scope: &File,
        mut unlink: impl FnMut(&File, &OsStr, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        // A held retired directory is the cached receipt; never adopt a new
        // object that later reuses its former name.
        if self.file.metadata()?.nlink() != 0 {
            self.identity.at(scope, OsStr::new(ROOT))?;
            fchmod(&self.file, Mode::from_raw_mode(0o700))?;
        }
        let result = (|| {
            retire_owned_entry(
                &self.file,
                OsStr::new(STAGING),
                &self.staging,
                self.staging_identity,
                FileType::Directory,
                true,
                &mut unlink,
            )?;
            retire_owned_entry(
                scope,
                OsStr::new(ROOT),
                &self.file,
                self.identity,
                FileType::Directory,
                true,
                &mut unlink,
            )
        })();
        if result.is_err() && self.file.metadata()?.nlink() != 0 {
            fchmod(&self.file, Mode::from_raw_mode(0o500))?;
        }
        result
    }
}

fn unlink_os(parent: &File, name: &OsStr, flags: AtFlags) -> io::Result<()> {
    unlinkat(parent, name, flags).map_err(Into::into)
}

fn retire_owned_entry(
    parent: &File,
    name: &OsStr,
    file: &File,
    identity: FileIdentity,
    kind: FileType,
    allow_absent_name: bool,
    mut unlink: impl FnMut(&File, &OsStr, AtFlags) -> io::Result<()>,
) -> io::Result<()> {
    let should_unlink = if allow_absent_name {
        identity.held(file, kind)?.nlink() != 0 && entry_present_os(parent, name, identity)?
    } else if file.metadata()?.nlink() != 0 {
        identity.at(parent, name)?;
        true
    } else {
        false
    };
    if should_unlink {
        let flags = if kind == FileType::Directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match unlink(parent, name, flags) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    identity.retired(file, kind)
}

fn entry_present_os(parent: &File, name: &OsStr, identity: FileIdentity) -> io::Result<bool> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => identity.at(parent, name).map(|()| true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Caller supplies an existing 0700 private state parent; prepares only the five fixed OBEX launch
/// directories without activating a daemon.
/// Parent authority and observed identity survive a failed open; an unknown post-mkdir identity
/// remains unresolved rather than guessed.
#[derive(Default)]
struct LaunchDirectory {
    created: bool,
    identity: Option<FileIdentity>,
    file: Option<File>,
    retired: bool,
}

impl LaunchDirectory {
    fn create(&mut self, parent: &File, name: &OsStr, uid: u32) -> io::Result<()> {
        mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
        self.created = true;
        let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Err(refused("The new Bluetooth scaffold is not a directory."));
        }
        self.identity = Some(FileIdentity {
            device: stat.st_dev,
            inode: stat.st_ino,
        });
        self.hold(parent, name, uid)?;
        fchmod(self.file()?, Mode::from_raw_mode(0o700))?;
        Ok(())
    }

    fn hold(&mut self, parent: &File, name: &OsStr, uid: u32) -> io::Result<()> {
        let expected = self
            .identity
            .ok_or_else(|| refused("The partial Bluetooth directory has no observed identity."))?;
        if self.file.is_none() {
            self.file = Some(directory_at(parent, name)?);
        }
        let metadata = self.file()?.metadata()?;
        if !metadata.is_dir()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
            || FileIdentity::of(&metadata) != expected
        {
            return Err(refused(
                "The partial Bluetooth directory changed identity or privacy.",
            ));
        }
        Ok(())
    }

    fn file(&self) -> io::Result<&File> {
        self.file
            .as_ref()
            .ok_or_else(|| refused("The partial Bluetooth directory is not held."))
    }

    fn retire(&mut self, parent: &File, name: &OsStr, uid: u32) -> io::Result<()> {
        if !self.created || self.retired {
            return Ok(());
        }
        self.hold(parent, name, uid)?;
        let identity = self.identity.expect("held directory has an identity");
        retire_owned_entry(
            parent,
            name,
            self.file()?,
            identity,
            FileType::Directory,
            false,
            unlink_os,
        )?;
        self.retired = true;
        self.file = None;
        Ok(())
    }
}

/// Fixed-field OBEX preparation only, retained in the SAME ExchangeLaunch job
/// before its first mkdir. No daemon or receive authorization exists here.
struct PendingLaunchSpec {
    launch: RequestId,
    uid: u32,
    parent: File,
    path: PathBuf,
    scope_name: String,
    scope: LaunchDirectory,
    root: LaunchDirectory,
    staging: LaunchDirectory,
    bus: LaunchDirectory,
    custody: LaunchDirectory,
    config: Option<File>,
    config_identity: Option<FileIdentity>,
    claiming: Option<File>,
    claiming_identity: Option<FileIdentity>,
    lease: Option<HeldLock>,
    lease_published: bool,
    recovery: Option<Arc<super::recovery::RecoveryScope>>,
}

impl PendingLaunchSpec {
    fn new(parent: &Path, launch: RequestId) -> io::Result<Self> {
        if !launch.valid() {
            return Err(refused("The Bluetooth launch has no exact identity."));
        }
        let uid = unprivileged_account(&fs::read_to_string("/proc/self/status")?)?;
        let parent_file = absolute_directory(parent)?;
        private_directory(&parent_file, uid, 0o700)?;
        let scope_name = format!("obex-{:x}-{:x}", launch.owner, launch.serial);
        Ok(Self {
            launch,
            uid,
            path: parent.join(&scope_name),
            scope_name,
            parent: parent_file,
            scope: LaunchDirectory::default(),
            root: LaunchDirectory::default(),
            staging: LaunchDirectory::default(),
            bus: LaunchDirectory::default(),
            custody: LaunchDirectory::default(),
            config: None,
            config_identity: None,
            claiming: None,
            claiming_identity: None,
            lease: None,
            lease_published: false,
            recovery: None,
        })
    }

    fn build(&mut self) -> io::Result<LaunchSpec> {
        self.scope
            .create(&self.parent, OsStr::new(&self.scope_name), self.uid)?;
        self.root
            .create(self.scope.file()?, OsStr::new(ROOT), self.uid)?;
        self.staging
            .create(self.root.file()?, OsStr::new(STAGING), self.uid)?;
        fchmod(self.root.file()?, Mode::from_raw_mode(0o500))?;
        self.claiming = Some(
            openat(
                self.scope.file()?,
                "custody.claiming",
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )?
            .into(),
        );
        let claiming = self
            .claiming
            .as_ref()
            .expect("claim retained before metadata");
        self.claiming_identity = Some(FileIdentity::of(&claiming.metadata()?));
        self.lease = Some(super::recovery::RecoveryScope::lock_prepared(
            claiming.try_clone()?,
        )?);
        self.custody
            .create(self.scope.file()?, OsStr::new("custody"), self.uid)?;
        rustix::fs::renameat_with(
            self.scope.file()?,
            "custody.claiming",
            self.scope.file()?,
            "custody.lock",
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        self.lease_published = true;
        // Complete all fallible clones/observations before moving the lease.
        let directory = self.scope.file()?.try_clone()?;
        let records = self.custody.file()?.try_clone()?;
        let identities = [
            self.scope.identity.unwrap(),
            self.custody.identity.unwrap(),
            self.claiming_identity.unwrap(),
        ];
        self.recovery = Some(super::recovery::RecoveryScope::from_prepared(
            directory,
            records,
            self.lease.take().expect("actual recovery lease retained"),
            self.launch,
            self.uid,
            identities,
        ));
        self.custody.file()?.sync_all()?;
        self.scope.file()?.sync_all()?;
        self.parent.sync_all()?;
        self.bus
            .create(self.scope.file()?, OsStr::new("bus"), self.uid)?;
        self.config = Some(
            openat(
                self.scope.file()?,
                "bus.conf",
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )?
            .into(),
        );
        let bus = self.bus.file()?.try_clone()?;
        // Retain dir FD and use /proc/<pid>/fd/<fd>/socket so the UNIX socket path fits within
        // sockaddr_un's length limit.
        let socket = PathBuf::from(format!(
            "/proc/{}/fd/{}/socket",
            std::process::id(),
            bus.as_raw_fd()
        ));
        let address = bus_address(&socket);
        let config = self.config.as_mut().expect("config retained before writes");
        self.config_identity = Some(FileIdentity::of(&config.metadata()?));
        // No service directories, includes, starter or systemd activation.
        write_bus_config(config, self.uid, &address)?;
        Ok(LaunchSpec {
            launch: self.launch,
            scope_identity: self.scope.identity.unwrap(),
            parent: self.parent.try_clone()?,
            scope: self.scope.file()?.try_clone()?,
            scope_name: self.scope_name.clone(),
            path: self.path.clone(),
            root: GuardRoot {
                file: self.root.file()?.try_clone()?,
                staging: self.staging.file()?.try_clone()?,
                identity: self.root.identity.unwrap(),
                staging_identity: self.staging.identity.unwrap(),
                path: self.path.join(ROOT),
                uid: self.uid,
            },
            bus,
            config: self.config.as_ref().expect("config retained").try_clone()?,
            config_identity: self.config_identity.unwrap(),
            socket_cleanup: Mutex::new(SocketCleanup::Unobserved),
            address,
            socket,
            recovery: Arc::clone(self.recovery.as_ref().expect("scope retained before sync")),
        })
    }

    fn retire_file(
        parent: &File,
        name: &str,
        file: &mut Option<File>,
        expected: &mut Option<FileIdentity>,
    ) -> io::Result<()> {
        let Some(held) = file.as_ref() else {
            return Ok(());
        };
        let identity = match *expected {
            Some(identity) => identity,
            None => {
                let metadata = held.metadata()?;
                if !metadata.is_file() {
                    return Err(refused("The partial Bluetooth file is not regular."));
                }
                let identity = FileIdentity::of(&metadata);
                *expected = Some(identity);
                identity
            }
        };
        retire_owned_entry(
            parent,
            OsStr::new(name),
            held,
            identity,
            FileType::RegularFile,
            false,
            unlink_os,
        )?;
        *file = None;
        Ok(())
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if !self.scope.created {
            return Ok(());
        }
        if self.scope.retired {
            return self.parent.sync_all();
        }
        self.scope
            .hold(&self.parent, OsStr::new(&self.scope_name), self.uid)?;
        let scope = self.scope.file()?;
        if let Some(recovery) = &self.recovery {
            recovery.cleanup_empty()?;
        }
        Self::retire_file(
            scope,
            "bus.conf",
            &mut self.config,
            &mut self.config_identity,
        )?;
        self.bus.retire(scope, OsStr::new("bus"), self.uid)?;
        self.custody
            .retire(scope, OsStr::new("custody"), self.uid)?;
        Self::retire_file(
            scope,
            if self.lease_published {
                "custody.lock"
            } else {
                "custody.claiming"
            },
            &mut self.claiming,
            &mut self.claiming_identity,
        )?;
        // The same actual lease remains held until its inode was retired.
        if let Some(lease) = &self.lease {
            self.claiming_identity
                .ok_or_else(|| refused("The partial recovery lease has no identity."))?
                .retired(lease.file(), FileType::RegularFile)?;
        }
        self.lease = None;
        self.recovery = None;
        if self.root.created && !self.root.retired {
            self.root.hold(scope, OsStr::new(ROOT), self.uid)?;
            fchmod(self.root.file()?, Mode::from_raw_mode(0o700))?;
            self.staging
                .retire(self.root.file()?, OsStr::new(STAGING), self.uid)?;
            self.root.retire(scope, OsStr::new(ROOT), self.uid)?;
        }
        self.scope
            .retire(&self.parent, OsStr::new(&self.scope_name), self.uid)?;
        self.parent.sync_all()
    }
}

enum SocketCleanup {
    Unobserved,
    AbsentBeforeCapture,
    Held {
        file: File,
        identity: Option<FileIdentity>,
    },
    Retired,
}

pub(super) struct LaunchSpec {
    launch: RequestId,
    parent: File,
    scope: File,
    scope_identity: FileIdentity,
    scope_name: String,
    path: PathBuf,
    root: GuardRoot,
    bus: File,
    config: File,
    config_identity: FileIdentity,
    socket_cleanup: Mutex<SocketCleanup>,
    address: String,
    socket: PathBuf,
    recovery: Arc<super::recovery::RecoveryScope>,
}

impl LaunchSpec {
    pub(super) fn prepare(parent: &Path, launch: RequestId) -> io::Result<Self> {
        let mut pending = PendingLaunchSpec::new(parent, launch)?;
        pending.build().map_err(|error| {
            // No provider or receive admission exists during preparation.
            // Even here remove only known, empty directories, never a tree.
            let cleanup = pending.cleanup();
            io::Error::new(
                error.kind(),
                match cleanup {
                    Ok(()) => error.to_string(),
                    Err(cleanup) => format!(
                        "{error}; cleanup unfinished: {cleanup} (storage: {})",
                        pending.path.display()
                    ),
                },
            )
        })
    }

    pub(super) fn bus_address(&self) -> &str {
        &self.address
    }

    pub(super) fn probe_guard(&self) -> io::Result<GuardObservation> {
        self.verify()?;
        self.root.probe(&self.scope)
    }

    fn verify(&self) -> io::Result<()> {
        self.verify_scope()?;
        self.config_identity
            .at(&self.scope, OsStr::new("bus.conf"))?;
        FileIdentity::of(&self.bus.metadata()?).at(&self.scope, OsStr::new("bus"))?;
        self.root.verify(&self.scope)
    }

    fn verify_scope(&self) -> io::Result<()> {
        private_directory(&self.parent, self.root.uid, 0o700)?;
        private_directory(&self.scope, self.root.uid, 0o700)?;
        private_directory(&self.bus, self.root.uid, 0o700)?;
        self.scope_identity
            .at(&self.parent, OsStr::new(&self.scope_name))?;
        let visible = absolute_directory(&self.path)?;
        if FileIdentity::of(&visible.metadata()?) != self.scope_identity {
            return Err(refused("The owned Bluetooth launch directory changed."));
        }
        Ok(())
    }

    fn bus_command(&self) -> NativeLaunch {
        let mut config = OsString::from("--config-file=");
        config.push(self.path.join("bus.conf"));
        NativeLaunch {
            executable: BUS_EXECUTABLE,
            arguments: vec![
                "--nofork".into(),
                "--nopidfile".into(),
                config,
                format!("--address={}", self.address).into(),
                "--print-address=1".into(),
            ],
            environment: Vec::new(),
            stdout_pipe: true,
            stderr_pipe: false,
        }
    }

    fn provider_command(&self, executable: &'static str) -> io::Result<NativeLaunch> {
        self.verify()?;
        Ok(NativeLaunch {
            executable,
            arguments: vec![
                "--nodetach".into(),
                "--root".into(),
                self.root.path.as_os_str().to_owned(),
                "--plugin=opp,filesystem,bluetooth".into(),
                "--debug=obexd/plugins/bluetooth.c".into(),
            ],
            environment: vec![
                ("DBUS_SESSION_BUS_ADDRESS", self.address.clone().into()),
                (
                    "DBUS_SYSTEM_BUS_ADDRESS",
                    "unix:path=/run/dbus/system_bus_socket".into(),
                ),
            ],
            stdout_pipe: false,
            stderr_pipe: true,
        })
    }

    /// Called only after the owner reaped every native process. Retained
    /// payloads refuse cleanup; their recovery ledger entries remain owned.
    fn remove_empty(&self) -> io::Result<()> {
        private_directory(&self.parent, self.root.uid, 0o700)?;
        private_directory(&self.scope, self.root.uid, 0o700)?;
        self.root.remove_empty(&self.scope)?;
        self.remove_bus()?;
        self.recovery.cleanup_empty()?;
        retire_owned_entry(
            &self.parent,
            OsStr::new(&self.scope_name),
            &self.scope,
            self.scope_identity,
            FileType::Directory,
            true,
            unlink_os,
        )?;
        self.parent.sync_all()?;
        Ok(())
    }

    /// Worker only, after the exact bus was reaped or never attempted. A
    /// socket absent before any capture is recorded separately; it supplies
    /// no claim that an original socket FD was held and positively retired.
    fn remove_bus(&self) -> io::Result<()> {
        let mut socket = self
            .socket_cleanup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*socket, SocketCleanup::Unobserved) {
            match openat(
                &self.bus,
                "socket",
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => {
                    let file: File = fd.into();
                    *socket = SocketCleanup::Held {
                        file,
                        identity: None,
                    };
                }
                Err(rustix::io::Errno::NOENT) => *socket = SocketCleanup::AbsentBeforeCapture,
                Err(error) => return Err(error.into()),
            }
        }
        if let SocketCleanup::Held { file, identity } = &mut *socket {
            if identity.is_none() {
                let metadata = file.metadata()?;
                if !metadata.file_type().is_socket() {
                    return Err(refused("The owned Bluetooth bus socket changed."));
                }
                *identity = Some(FileIdentity::of(&metadata));
            }
            retire_owned_entry(
                &self.bus,
                OsStr::new("socket"),
                file,
                identity.expect("held socket identity checked"),
                FileType::Socket,
                true,
                unlink_os,
            )?;
            *socket = SocketCleanup::Retired;
        }
        retire_owned_entry(
            &self.scope,
            OsStr::new("bus"),
            &self.bus,
            FileIdentity::of(&self.bus.metadata()?),
            FileType::Directory,
            true,
            unlink_os,
        )?;
        retire_owned_entry(
            &self.scope,
            OsStr::new("bus.conf"),
            &self.config,
            self.config_identity,
            FileType::RegularFile,
            true,
            unlink_os,
        )?;
        self.scope.sync_all()
    }
}

/// Storage admission is not transfer consent. The adapter retains this exact
/// lease/recovery entry before returning its path from AuthorizePush.
pub(super) struct ReceiveStage {
    launch: RequestId,
    offer: IncomingOffer,
    identity: FileIdentity,
    path: PathBuf,
    directory_identity: FileIdentity,
    parent: File,
    directory: File,
    file: File,
    name: String,
    ticket: Option<super::recovery::Ticket>,
}

impl ReceiveStage {
    pub(super) fn install_ticket(&mut self, ticket: super::recovery::Ticket) {
        self.ticket = Some(ticket);
    }
    pub(super) fn launch_id(&self) -> RequestId {
        self.launch
    }
    pub(super) fn offer(&self) -> &IncomingOffer {
        &self.offer
    }
    pub(super) fn location(&self) -> super::recovery::Location {
        super::recovery::Location {
            name: self.name.clone(),
            directory: self.directory_identity,
            payload: self.identity,
        }
    }
    pub(super) fn parent_directory(&self) -> &File {
        &self.parent
    }
    pub(super) fn sync_admission(&self) -> io::Result<()> {
        self.verify()?;
        self.file.sync_all()?;
        self.directory.sync_all()?;
        self.parent.sync_all()
    }
    #[cfg(test)]
    pub(super) fn provider_path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(super) fn identity(&self) -> FileIdentity {
        self.identity
    }

    fn verify(&self) -> io::Result<Metadata> {
        self.directory_identity
            .at(&self.parent, OsStr::new(&self.name))?;
        self.identity.at(&self.directory, OsStr::new(PAYLOAD))?;
        self.held_metadata()
    }

    fn held_metadata(&self) -> io::Result<Metadata> {
        let metadata = self.file.metadata()?;
        if !metadata.is_file() || FileIdentity::of(&metadata) != self.identity {
            return Err(refused("The received Bluetooth data changed identity."));
        }
        Ok(metadata)
    }

    #[cfg(test)]
    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            launch: self.launch,
            offer: self.offer.clone(),
            identity: self.identity,
            path: self.path.clone(),
            directory_identity: self.directory_identity,
            parent: self.parent.try_clone()?,
            directory: self.directory.try_clone()?,
            file: self.file.try_clone()?,
            name: self.name.clone(),
            ticket: self.ticket.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreparationStatus {
    Pending,
    Working,
    Ready,
    Failed { reason: String },
    Taken,
    Cleaned,
}

/// Retain a clone before attempting to spawn its finite worker. The provider
/// also retains it, including failures with actual reservation capabilities.
#[derive(Clone)]
pub(super) struct StagePreparation(Arc<Mutex<PreparationJob>>, Arc<IncomingOffer>);

struct PreparationJob {
    root: Option<GuardRoot>,
    scope: Option<File>,
    recovery: Arc<super::recovery::RecoveryScope>,
    launch: RequestId,
    offer: IncomingOffer,
    destination: Destination,
    status: PreparationStatus,
    stage: Option<ReceiveStage>,
    cleaning: Option<ClosedStage>,
    retained: RefCell<UnadmittedReservations>,
    count: NativeWorkCount,
}

impl StagePreparation {
    pub(super) fn status(&self) -> PreparationStatus {
        match self.0.try_lock() {
            Ok(job) => job.status.clone(),
            Err(std::sync::TryLockError::WouldBlock) => PreparationStatus::Working,
            Err(std::sync::TryLockError::Poisoned(_)) => PreparationStatus::Failed {
                reason: "The retained preparation worker ended unexpectedly.".into(),
            },
        }
    }

    /// No stage capability is returned or lost through this fallible result.
    /// The job retains it before metadata encoding, syncing or checkpointing.
    pub(super) fn run(&self) -> Result<(), String> {
        let mut job = self
            .0
            .lock()
            .map_err(|_| "The retained preparation worker needs cleanup.".to_owned())?;
        if job.status == PreparationStatus::Ready {
            return Ok(());
        }
        if job.status != PreparationStatus::Pending {
            return Err("This preparation was already run or settled.".into());
        }
        job.status = PreparationStatus::Working;
        let result: io::Result<()> = (|| {
            let root = job.root.as_ref().expect("pending preparation retains root");
            let stage = root.stage(
                job.scope.as_ref().expect("scope retained"),
                job.launch,
                &job.offer,
                &job.retained,
            )?;
            job.stage = Some(stage);
            let root = job.root.as_ref().expect("root retained");
            root.file.sync_all()?;
            let identity = root.identity;
            let recovery = Arc::clone(&job.recovery);
            let destination = job.destination.clone();
            recovery.admit(
                job.stage
                    .as_mut()
                    .expect("stage retained before checkpoint"),
                identity,
                &destination,
            )?;
            Ok(())
        })();
        job.root = None;
        job.scope = None;
        job.count.accepted();
        match result {
            Ok(()) => {
                job.status = PreparationStatus::Ready;
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                job.status = PreparationStatus::Failed {
                    reason: reason.clone(),
                };
                Err(reason)
            }
        }
    }

    /// This exact reservation has never been handed to obexd. It is safe to
    /// discard on a worker even when an approval expired or spawn failed.
    /// Partial failures retain flags and the actual descriptors for retry.
    pub(super) fn cleanup_unadmitted(&self) -> io::Result<()> {
        let mut job = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.0.clear_poison();
        if matches!(
            job.status,
            PreparationStatus::Taken | PreparationStatus::Cleaned
        ) {
            return Ok(());
        }
        job.status = PreparationStatus::Failed {
            reason: "This unadmitted preparation is being cleaned up.".into(),
        };
        if job.cleaning.is_none() && job.stage.is_some() {
            let bytes = job
                .stage
                .as_ref()
                .expect("stage retained")
                .held_metadata()?
                .len();
            let stage = job.stage.take().expect("stage checked before removal");
            job.cleaning = Some(ClosedStage {
                stage,
                bytes,
                completeness: CompletionUnconfirmed {
                    reason: "This private reservation was never granted to the provider.".into(),
                },
                closure: ClosureEvidence::UnadmittedReservation,
                payload_present: true,
                directory_present: true,
                publication: None,
                retention: None,
                retention_failure: None,
                disposition_durable: false,
            });
        }
        if let Some(stage) = &mut job.cleaning {
            stage.discard()?;
        }
        job.cleaning = None;
        job.retained.borrow_mut().cleanup()?;
        job.count.accepted();
        job.root = None;
        job.scope = None;
        job.status = PreparationStatus::Cleaned;
        Ok(())
    }
}

/// Feature-specific retained native work. Ready means the actual result is
/// already held in the job; only the actor may accept it and retire ownership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NativeWorkStatus {
    Pending,
    Working,
    Ready,
    Failed { reason: String },
    Taken,
}

struct NativeWorkCount {
    counter: Arc<AtomicUsize>,
    counted: bool,
}
impl NativeWorkCount {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self {
            counter: Arc::clone(counter),
            counted: true,
        }
    }
    fn accepted(&mut self) {
        if self.counted {
            self.counter.fetch_sub(1, Ordering::AcqRel);
            self.counted = false;
        }
    }
}
impl Drop for NativeWorkCount {
    fn drop(&mut self) {
        self.accepted();
    }
}

pub(super) trait NativeWorkJob {
    fn status(&self) -> &NativeWorkStatus;
    fn status_mut(&mut self) -> &mut NativeWorkStatus;
}

pub(super) fn work_status<J: NativeWorkJob>(mutex: &Mutex<J>, poisoned: &str) -> NativeWorkStatus {
    match mutex.try_lock() {
        Ok(job) => job.status().clone(),
        Err(std::sync::TryLockError::WouldBlock) => NativeWorkStatus::Working,
        Err(std::sync::TryLockError::Poisoned(_)) => NativeWorkStatus::Failed {
            reason: poisoned.into(),
        },
    }
}

pub(super) fn run_work_job<J: NativeWorkJob, E: ToString>(
    mutex: &Mutex<J>,
    work: impl FnOnce(&mut J) -> Result<(), E>,
) -> Result<(), String> {
    let mut job = mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mutex.clear_poison();
    if matches!(
        job.status(),
        NativeWorkStatus::Ready | NativeWorkStatus::Taken
    ) {
        return Ok(());
    }
    *job.status_mut() = NativeWorkStatus::Working;
    match work(&mut job) {
        Ok(()) => {
            *job.status_mut() = NativeWorkStatus::Ready;
            Ok(())
        }
        Err(error) => {
            let reason = error.to_string();
            *job.status_mut() = NativeWorkStatus::Failed {
                reason: reason.clone(),
            };
            Err(reason)
        }
    }
}

/// This is the exact native-child subset, not the Runtime or Agent behind a
/// mutex. The owner retains this job before any worker can be spawned.
#[derive(Clone)]
pub(super) struct ProviderStop(Arc<Mutex<StopJob>>);
struct StopJob {
    daemon: Option<OwnedChild>,
    bus: Option<OwnedChild>,
    profile_reader: Option<ProfileReader>,
    bus_stdout: Option<ChildStdout>,
    daemon_exit: Option<ExitStatus>,
    bus_exit: Option<ExitStatus>,
    status: NativeWorkStatus,
    count: NativeWorkCount,
}
impl NativeWorkJob for StopJob {
    fn status(&self) -> &NativeWorkStatus {
        &self.status
    }
    fn status_mut(&mut self) -> &mut NativeWorkStatus {
        &mut self.status
    }
}

impl ProviderStop {
    pub(super) fn status(&self) -> NativeWorkStatus {
        work_status(&self.0, "The retained native stop worker needs a retry.")
    }
    /// Worker only. A reap or join failure leaves its exact handle in the job.
    pub(super) fn run(&self) -> Result<(), String> {
        run_work_job(&self.0, |job| -> io::Result<()> {
            if let Some(child) = &mut job.daemon {
                job.daemon_exit = Some(child.terminate_and_wait()?);
                job.daemon = None;
            }
            if let Some(reader) = &mut job.profile_reader {
                reader.finish()?;
            }
            job.profile_reader = None;
            if let Some(child) = &mut job.bus {
                job.bus_exit = Some(child.terminate_and_wait()?);
                job.bus = None;
            }
            // The exact writer is reaped before its read pipe is released.
            job.bus_stdout = None;
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FinalizationMode {
    Empty,
    Keep,
}
#[derive(Clone)]
pub(super) struct ProviderFinalization(Arc<Mutex<FinalizationJob>>, Arc<LaunchSpec>);
struct FinalizationJob {
    mode: FinalizationMode,
    result: Option<Option<super::recovery::RecoveryHandoff>>,
    status: NativeWorkStatus,
    count: NativeWorkCount,
}
impl NativeWorkJob for FinalizationJob {
    fn status(&self) -> &NativeWorkStatus {
        &self.status
    }
    fn status_mut(&mut self) -> &mut NativeWorkStatus {
        &mut self.status
    }
}
impl ProviderFinalization {
    #[cfg(test)]
    pub(super) fn status(&self) -> NativeWorkStatus {
        work_status(
            &self.0,
            "The retained storage finalization worker needs a retry.",
        )
    }
    /// Only immutable held scaffold/custody capabilities enter this worker.
    /// No Runtime, Agent or process guard is put behind a storage mutex.
    pub(super) fn run(&self) -> Result<(), String> {
        run_work_job(&self.0, |job| -> io::Result<()> {
            let result = match job.mode {
                FinalizationMode::Empty => self.1.remove_empty().map(|()| None)?,
                FinalizationMode::Keep => {
                    self.1.remove_bus()?;
                    Some(self.1.recovery.handoff()?)
                }
            };
            job.result = Some(result);
            Ok(())
        })
    }
}

/// Minted only when the actor accepts its own retained stop job. Neither a
/// stored PID nor an untrusted status value can construct this receipt.
#[derive(Clone)]
pub(super) struct ProviderReaped {
    guard: Arc<RouteGuard>,
    launch: RequestId,
    scope: FileIdentity,
    provider: Option<ProviderId>,
    daemon_exit: Option<ExitStatus>,
}

#[derive(Clone)]
pub(super) struct ClosePreparation(Arc<Mutex<CloseJob>>, Arc<CloseKey>);
struct CloseKey {
    guard: Arc<RouteGuard>,
    launch: RequestId,
    scope: FileIdentity,
    offer: IncomingOffer,
    closure: ClosureEvidence,
}
struct CloseJob {
    stage: Option<ReceiveStage>,
    closed: Option<ClosedStage>,
    status: NativeWorkStatus,
    count: NativeWorkCount,
}
impl NativeWorkJob for CloseJob {
    fn status(&self) -> &NativeWorkStatus {
        &self.status
    }
    fn status_mut(&mut self) -> &mut NativeWorkStatus {
        &mut self.status
    }
}
impl ClosePreparation {
    pub(super) fn matches_terminal(&self, evidence: &super::receive::StreamClosed) -> bool {
        evidence.matches(self.1.launch, &self.1.offer)
            && matches!(self.1.closure, ClosureEvidence::AuthorizedTerminal { authorization_serial, failed }
                if authorization_serial == self.1.offer.authorization_serial && failed == evidence.failed())
    }
    pub(super) fn same_job(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(super) fn offer(&self) -> &IncomingOffer {
        &self.1.offer
    }
    #[cfg(test)]
    pub(super) fn status(&self) -> NativeWorkStatus {
        work_status(&self.0, "The retained receive close worker needs a retry.")
    }
    /// Metadata reads occur only here. Adopt the original descriptors without
    /// cloning them; failures retain the actual original stage in this job.
    pub(super) fn run(&self) -> Result<(), String> {
        run_work_job(&self.0, |job| -> io::Result<()> {
            let bytes = job
                .stage
                .as_ref()
                .ok_or_else(|| refused("The retained close stage is missing."))?
                .held_metadata()?
                .len();
            let stage = job
                .stage
                .take()
                .expect("stage metadata was checked while held");
            job.closed = Some(closed_owned(stage, bytes, self.1.closure.clone()));
            Ok(())
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompletionUnconfirmed {
    pub reason: String,
}

pub(super) struct ClosedStage {
    stage: ReceiveStage,
    pub bytes: u64,
    pub completeness: CompletionUnconfirmed,
    pub closure: ClosureEvidence,
    payload_present: bool,
    directory_present: bool,
    publication: Option<seeddesk_atomic_file::Published>,
    retention: Option<super::recovery::RetentionCopy>,
    retention_failure: Option<io::Error>,
    disposition_durable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ClosureEvidence {
    UnadmittedReservation,
    RecoveredCustody {
        record: String,
    },
    ProviderReaped {
        status: ExitStatus,
    },
    AuthorizedTerminal {
        authorization_serial: u32,
        failed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileRelease {
    Unproven,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settlement {
    pub daemon_exit: Option<ExitStatus>,
    pub bus_exit: Option<ExitStatus>,
    pub scaffold_removed: bool,
    pub profile_release: ProfileRelease,
}

/// Observations for the parent-controlled sampler, never signal authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiagnosticIdentity {
    pub launch: RequestId,
    pub scope: FileIdentity,
    pub root: FileIdentity,
    pub private_root: PathBuf,
    pub private_bus_id: Option<String>,
    pub provider: Option<ProviderId>,
    pub bus_pid: Option<u32>,
    pub daemon_pid: Option<u32>,
}

/// A fixed-version diagnostic receipt, never authenticated BlueZ ownership or
/// profile-release proof. Unknown log framing remains Pending/Failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProfileLogState {
    #[default]
    Pending,
    RegisteredCandidate,
    Collision,
    Lost,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProfileLog {
    pub state: ProfileLogState,
    pub bytes: u64,
    pub ended: bool,
}

struct ProfileReader {
    observation: Arc<Mutex<ProfileLog>>,
    changed: Arc<wait::Signal>,
    worker: Option<JoinHandle<()>>,
}

fn record_profile_change(
    observation: &Mutex<ProfileLog>,
    changed: &wait::Signal,
    change: impl FnOnce(&mut ProfileLog),
) {
    if let Ok(mut log) = observation.lock() {
        change(&mut log);
    }
    changed.notify();
}

impl ProfileReader {
    fn start(mut pipe: ChildStderr, pid: u32) -> io::Result<Self> {
        let observation = Arc::new(Mutex::new(ProfileLog::default()));
        let changed = Arc::new(wait::Signal::new());
        let recorded = Arc::clone(&observation);
        let notify = Arc::clone(&changed);
        let worker = std::thread::Builder::new()
            .name("obex-profile-log".into())
            .spawn(move || {
                let mut chunk = [0u8; 1024];
                let mut line = Vec::with_capacity(1024);
                let mut overlong = false;
                loop {
                    let count = match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(count) => count,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            record_profile_change(&recorded, &notify, |log| {
                                log.state = ProfileLogState::Failed;
                            });
                            break;
                        }
                    };
                    record_profile_change(&recorded, &notify, |log| {
                        log.bytes = log.bytes.saturating_add(count as u64);
                    });
                    for byte in &chunk[..count] {
                        if *byte == b'\n' {
                            if !overlong {
                                record_profile_change(&recorded, &notify, |log| {
                                    observe_profile_line(log, &line, pid)
                                });
                            }
                            line.clear();
                            overlong = false;
                        } else if !overlong {
                            if line.len() == 4096 {
                                overlong = true;
                                line.clear();
                                record_profile_change(&recorded, &notify, |log| {
                                    log.state = ProfileLogState::Failed;
                                });
                            } else {
                                line.push(*byte);
                            }
                        }
                    }
                }
                record_profile_change(&recorded, &notify, |log| {
                    if !line.is_empty() || overlong {
                        log.state = ProfileLogState::Failed;
                    }
                    log.ended = true;
                });
            })?;
        Ok(Self {
            observation,
            changed,
            worker: Some(worker),
        })
    }

    fn snapshot(&self) -> ProfileLog {
        self.observation
            .lock()
            .map(|log| *log)
            .unwrap_or(ProfileLog {
                state: ProfileLogState::Failed,
                bytes: 0,
                ended: true,
            })
    }

    fn try_snapshot(&self) -> Option<ProfileLog> {
        match self.observation.try_lock() {
            Ok(log) => Some(*log),
            Err(std::sync::TryLockError::WouldBlock) => None,
            Err(std::sync::TryLockError::Poisoned(_)) => Some(ProfileLog {
                state: ProfileLogState::Failed,
                bytes: 0,
                ended: true,
            }),
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| {
                io::Error::other("The owned profile-log reader ended without its receipt.")
            })?;
        }
        Ok(())
    }
}

fn observe_profile_line(log: &mut ProfileLog, line: &[u8], pid: u32) {
    if matches!(
        log.state,
        ProfileLogState::Collision | ProfileLogState::Lost | ProfileLogState::Failed
    ) {
        return;
    }
    let Ok(line) = std::str::from_utf8(line) else {
        log.state = ProfileLogState::Failed;
        return;
    };
    let prefix = format!("obexd[{pid}]: ");
    let Some(line) = line.strip_prefix(&prefix) else {
        return;
    };
    if line == "obexd/plugins/bluetooth.c:register_profile_reply() Profile /org/bluez/obex/00001105_0000_1000_8000_00805f9b34fb registered" {
        log.state = ProfileLogState::RegisteredCandidate;
    } else if line.starts_with("bluetooth: RequestProfile error: org.bluez.Error.NotPermitted,") {
        log.state = ProfileLogState::Collision;
    } else if line.starts_with("bluetooth: RequestProfile error:") || line.starts_with("bluetooth: Failed to register profile") {
        log.state = ProfileLogState::Failed;
    } else if line == "obexd/plugins/bluetooth.c:name_released() org.bluez disappered" {
        log.state = ProfileLogState::Lost;
    }
}

impl ClosedStage {
    pub(super) fn from_recovery(recovered: super::recovery::Recovered) -> Self {
        let (ticket, reopened, offer, launch, record, bytes, reason) = recovered.into_parts();
        let stage = ReceiveStage {
            launch,
            offer,
            identity: reopened.location.payload,
            // descriptor-path: in-process this process reopens the payload
            // below its own held directory
            path: PathBuf::from(format!(
                "/proc/self/fd/{}/payload",
                reopened.directory.as_raw_fd()
            )),
            directory_identity: reopened.location.directory,
            parent: reopened.parent,
            directory: reopened.directory,
            file: reopened.file,
            name: reopened.location.name,
            ticket: Some(ticket),
        };
        Self {
            stage,
            bytes,
            completeness: CompletionUnconfirmed { reason },
            closure: ClosureEvidence::RecoveredCustody { record },
            payload_present: true,
            directory_present: true,
            publication: None,
            retention: None,
            retention_failure: None,
            disposition_durable: false,
        }
    }

    /// Bind the reducer's actual stage lease on a worker. Old recovered
    /// destination/consent metadata never supplies a new authority.
    pub(super) fn bind_recovery_stage(&self, stage: &StageId) -> io::Result<()> {
        if stage.lease == 0
            || stage.device != self.identity().device
            || stage.inode != self.identity().inode
            || stage.bytes != self.bytes
        {
            return Err(refused(
                "The recovery lease belongs to other received data.",
            ));
        }
        let ticket = self
            .stage
            .ticket
            .as_ref()
            .ok_or_else(|| refused("The stage has no recovery custody."))?;
        self.stage.file.sync_all()?;
        ticket.closed(self)?;
        ticket.bind_stage(stage)
    }

    /// Each worker turn copies at most 64 KiB. Syncing/checkpointing also
    /// belongs on that worker; the Agent must continue to be polled elsewhere.
    pub(super) fn retention_step(&mut self) -> io::Result<super::recovery::RetentionProgress> {
        self.retention_step_with(Self::cleanup_retention_reservation)
    }

    fn cleanup_retention_reservation(error: &mut io::Error) -> io::Result<()> {
        cleanup_reservation_failure(
            error,
            "The retained recovery reservation has no exact cleanup authority.",
        )
    }

    /// Worker only, with the original received data already closed. Never
    /// replace the stored error: it owns the exact failed reservation's caps.
    fn retry_retention_reservation(
        &mut self,
        cleanup: impl FnOnce(&mut io::Error) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(error) = &mut self.retention_failure {
            cleanup(error)?;
            self.retention_failure = None;
        }
        Ok(())
    }

    fn retention_step_with(
        &mut self,
        cleanup: impl FnOnce(&mut io::Error) -> io::Result<()>,
    ) -> io::Result<super::recovery::RetentionProgress> {
        self.retention_step_with_reserve(cleanup, super::recovery::RetentionCopy::reserve)
    }

    fn retention_step_with_reserve(
        &mut self,
        cleanup: impl FnOnce(&mut io::Error) -> io::Result<()>,
        reserve: impl FnOnce(&File) -> io::Result<super::recovery::RetentionCopy>,
    ) -> io::Result<super::recovery::RetentionProgress> {
        if self.publication.is_some() || !self.payload_present {
            return Err(refused(
                "This received stage already has a final disposition.",
            ));
        }
        self.retry_retention_reservation(cleanup)?;
        let ticket = self
            .stage
            .ticket
            .clone()
            .ok_or_else(|| refused("The stage has no durable custody ticket."))?;
        let metadata = self.stage.held_metadata()?;
        if metadata.len() != self.bytes {
            return Err(refused("Closed received data changed length."));
        }
        self.stage.file.sync_all()?;
        ticket.closed(self)?;
        if self.retention.is_none() && metadata.nlink() != 0 {
            self.stage.verify()?;
            self.stage.directory.sync_all()?;
            self.stage.parent.sync_all()?;
            return ticket.durable_original(&self.stage);
        }
        if self.retention.is_none() {
            match reserve(&self.stage.parent) {
                Ok(copy) => self.retention = Some(copy),
                Err(error) => {
                    let reason = error.to_string();
                    // Only the shared typed error owns a partial reservation.
                    // A plain preownership/proven-clean error has no additional
                    // capabilities to reconcile and must remain retryable.
                    if is_reservation_failure(&error) {
                        self.retention_failure = Some(error);
                    }
                    return Err(refused(&reason));
                }
            }
        }
        self.retention
            .as_mut()
            .expect("copy retained before first write")
            .step(&self.stage.file, self.bytes, &ticket, &self.stage.parent)
    }

    /// Separate ledger cleanup from publication's irreversible commit result.
    pub(super) fn checkpoint_disposition(&mut self) -> io::Result<()> {
        if self.disposition_durable {
            return Ok(());
        }
        if self.directory_present || self.payload_present {
            return Err(refused(
                "The original stage still needs explicit disposition cleanup.",
            ));
        }
        self.stage.parent.sync_all()?;
        if let Some(ticket) = &self.stage.ticket {
            ticket.cleanup_other_locations(
                &self.stage.parent,
                &self.stage.location(),
                self.retention.as_ref(),
            )?;
            ticket.disposed(self.publication.as_ref())?;
        }
        self.disposition_durable = true;
        Ok(())
    }
    pub(super) fn offer(&self) -> &IncomingOffer {
        &self.stage.offer
    }

    pub(super) fn identity(&self) -> FileIdentity {
        self.stage.identity
    }

    /// The publisher receives a held file, never authority from a pathname.
    #[cfg(test)]
    pub(super) fn held_file(&self) -> io::Result<File> {
        self.stage.held_metadata()?;
        self.stage.file.try_clone()
    }

    #[cfg(test)]
    pub(super) fn recovery_path(&self) -> &Path {
        &self.stage.path
    }

    pub(super) fn source_directory(&self) -> &File {
        &self.stage.directory
    }

    pub(super) fn source_name(&self) -> &OsStr {
        OsStr::new(PAYLOAD)
    }

    pub(super) fn payload(&self) -> &File {
        &self.stage.file
    }

    pub(super) fn recovery_ticket(&self) -> Option<&super::recovery::Ticket> {
        self.stage.ticket.as_ref()
    }

    /// Descriptive cached disposition, consumed only with the actual stage
    /// and its exact custody ticket by the recovery-release worker.
    pub(super) fn recovery_release_state(
        &self,
    ) -> (bool, Option<&seeddesk_atomic_file::Published>) {
        (self.disposition_durable, self.publication.as_ref())
    }

    fn record_publication(
        &mut self,
        published: &seeddesk_atomic_file::Published,
        consume_payload: bool,
        conflict_msg: &str,
        discarded_msg: &str,
    ) -> io::Result<()> {
        if let Some(previous) = &self.publication {
            return if previous == published {
                Ok(())
            } else {
                Err(refused(conflict_msg))
            };
        }
        if !self.payload_present {
            return Err(refused(discarded_msg));
        }
        self.publication = Some(published.clone());
        if consume_payload {
            self.payload_present = false;
        }
        Ok(())
    }

    /// The controller first matches its intended held destination and leaf.
    /// This boundary checks the exact payload receipt without any post-commit
    /// filesystem operation that could turn publication into a reported failure.
    pub(super) fn accept_publication(
        &mut self,
        published: &seeddesk_atomic_file::Published,
    ) -> io::Result<()> {
        if published.file.device != self.stage.identity.device
            || published.file.inode != self.stage.identity.inode
            || published.bytes != self.bytes
        {
            return Err(refused(
                "The publication receipt belongs to other received data.",
            ));
        }
        self.record_publication(
            published,
            true,
            "The received data already has a different publication receipt.",
            "The received data was already discarded.",
        )
    }

    /// Called only by the held-source publisher after its generic NewFile
    /// committed. The source remains for cleanup; cache receipt without IO so
    /// a later metadata error cannot change publication into a failed outcome.
    pub(super) fn accept_copied_publication(
        &mut self,
        source: &StageId,
        published: &seeddesk_atomic_file::Published,
    ) -> io::Result<()> {
        if source.lease == 0
            || source.device != self.stage.identity.device
            || source.inode != self.stage.identity.inode
            || source.bytes != self.bytes
            || published.bytes != self.bytes
        {
            return Err(refused(
                "The copy publication receipt belongs to other received data.",
            ));
        }
        self.record_publication(
            published,
            false,
            "This received data already has another publication receipt.",
            "The received source was already discarded.",
        )
    }

    /// Explicit Discard only; publishing is owned by the shared publisher.
    /// After publication this removes only the remaining empty private stage.
    /// A partial cleanup records each completed unlink for an idempotent retry.
    pub(super) fn discard(&mut self) -> io::Result<()> {
        self.discard_with(Self::cleanup_retention_reservation)
    }

    fn discard_with(
        &mut self,
        cleanup: impl FnOnce(&mut io::Error) -> io::Result<()>,
    ) -> io::Result<()> {
        self.discard_with_unlink(cleanup, unlink_os)
    }

    fn discard_with_unlink(
        &mut self,
        cleanup: impl FnOnce(&mut io::Error) -> io::Result<()>,
        mut unlink: impl FnMut(&File, &OsStr, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.disposition_durable {
            return Ok(());
        }
        self.retry_retention_reservation(cleanup)?;
        if let Some(ticket) = &self.stage.ticket {
            ticket.ensure_admitted()?;
            if self.publication.is_none() {
                ticket.discarding()?;
            }
        }
        if let Some(copy) = &mut self.retention {
            copy.discard()?;
        }
        if self.payload_present {
            let metadata = self.stage.held_metadata()?;
            if metadata.nlink() != 0 {
                self.stage.verify()?;
                match unlink(&self.stage.directory, OsStr::new(PAYLOAD), AtFlags::empty()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            // The provider may already have removed an aborted PUT name. Only
            // this same held inode's retirement permits skipping its unlink.
            self.stage
                .identity
                .retired(&self.stage.file, FileType::RegularFile)?;
            self.payload_present = false;
        }
        if self.directory_present {
            retire_owned_entry(
                &self.stage.parent,
                OsStr::new(&self.stage.name),
                &self.stage.directory,
                self.stage.directory_identity,
                FileType::Directory,
                false,
                &mut unlink,
            )?;
            self.directory_present = false;
        }
        self.checkpoint_disposition()
    }
}

pub(super) struct OwnedProvider {
    runtime: Option<Runtime>,
}

#[derive(Clone)]
pub(super) struct ExchangeLaunch {
    job: Arc<Mutex<LaunchJob>>,
    cancelled: Arc<AtomicBool>,
    cancellation: Arc<wait::Signal>,
}

struct LaunchJob {
    actor: RequestId,
    expected: ServiceBinding,
    status: NativeWorkStatus,
    partial: Option<PendingLaunchSpec>,
    owner: Option<OwnedProvider>,
    error: Option<String>,
}
impl NativeWorkJob for LaunchJob {
    fn status(&self) -> &NativeWorkStatus {
        &self.status
    }
    fn status_mut(&mut self) -> &mut NativeWorkStatus {
        &mut self.status
    }
}

pub(super) enum LaunchOutcome {
    Ready(OwnedProvider),
    Failed {
        owner: Option<OwnedProvider>,
        reason: String,
    },
}

/// Pure admission to ONE retained actor-global launch job. The helper retains
/// this capability before spawning its existing finite-worker notification.
pub(super) fn prepare_exchange(
    actor: RequestId,
    expected: ServiceBinding,
) -> Result<ExchangeLaunch, String> {
    if !actor.valid() || !expected.valid() {
        return Err("The exchange launch has no exact actor or selected BlueZ binding.".into());
    }
    Ok(ExchangeLaunch {
        cancelled: Arc::new(AtomicBool::new(false)),
        cancellation: Arc::new(wait::Signal::new()),
        job: Arc::new(Mutex::new(LaunchJob {
            actor,
            expected,
            status: NativeWorkStatus::Pending,
            partial: None,
            owner: None,
            error: None,
        })),
    })
}

impl ExchangeLaunch {
    #[cfg(test)]
    pub(super) fn status(&self) -> NativeWorkStatus {
        work_status(
            &self.job,
            "Interrupted exchange launch retains its native cleanup capabilities.",
        )
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.cancellation.notify();
        if let Ok(job) = self.job.try_lock() {
            if let Some(owner) = &job.owner {
                owner
                    .runtime()
                    .route_guard
                    .active
                    .store(false, Ordering::Release);
            }
        }
    }

    /// Worker only. A retry of a failed/interrupted launch performs cleanup of
    /// the SAME partial acquisition; it never starts another provider.
    pub(super) fn run(&self) -> Result<(), String> {
        let mut job = self
            .job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.job.clear_poison();
        if job.status == NativeWorkStatus::Ready {
            return Ok(());
        }
        if job.status == NativeWorkStatus::Taken {
            return Err("The exchange launch result was already adopted.".into());
        }
        if job.status == NativeWorkStatus::Working && job.error.is_none() {
            job.error = Some(
                "The exchange launch was interrupted; its original ownership is retained.".into(),
            );
        }
        if job.error.is_some() {
            if let Some(partial) = &mut job.partial {
                if let Err(error) = partial.cleanup() {
                    let reason = format!(
                        "{}; partial scaffold cleanup pending: {error}",
                        job.error.as_deref().unwrap()
                    );
                    job.status = NativeWorkStatus::Failed {
                        reason: reason.clone(),
                    };
                    return Err(reason);
                }
                job.partial = None;
            }
            let reason = job.error.clone().unwrap();
            job.status = NativeWorkStatus::Failed {
                reason: reason.clone(),
            };
            return Err(reason);
        }
        job.status = NativeWorkStatus::Working;
        let result: Result<(), String> = (|| {
            if self.cancelled.load(Ordering::Acquire) {
                return Err("The exchange launch was cancelled.".into());
            }
            let (base, _) = recovery_base().map_err(|error| error.to_string())?;
            job.partial =
                Some(PendingLaunchSpec::new(&base, job.actor).map_err(|error| error.to_string())?);
            let spec = job
                .partial
                .as_mut()
                .expect("retained before mkdir")
                .build()
                .map_err(|error| error.to_string())?;
            // Install the complete owner before dropping duplicate preparation
            // anchors or attempting any native bus/daemon spawn.
            job.owner = Some(OwnedProvider::new(spec));
            job.partial = None;
            if self.cancelled.load(Ordering::Acquire) {
                return Err("The exchange launch was cancelled.".into());
            }
            let expected = job.expected.clone();
            job.owner.as_mut().unwrap().admit_exchange(
                &expected,
                &self.cancelled,
                &self.cancellation,
            )
        })();
        match result {
            Ok(()) => {
                job.status = NativeWorkStatus::Ready;
                Ok(())
            }
            Err(reason) => {
                job.error = Some(reason.clone());
                job.status = NativeWorkStatus::Failed {
                    reason: reason.clone(),
                };
                // Cleanup failures retain the SAME actual partial state. A
                // later run retries it; take refuses until it is finalized.
                if let Some(partial) = &mut job.partial {
                    if partial.cleanup().is_ok() {
                        job.partial = None;
                    }
                }
                Err(reason)
            }
        }
    }

    /// Actor only, after its retained worker notification/join. Failed status
    /// alone never authorizes releasing a partially acquired scaffold.
    pub(super) fn take(&self) -> Result<LaunchOutcome, String> {
        let mut job = self
            .job
            .try_lock()
            .map_err(|_| "Exchange launch work still owns its resources.".to_owned())?;
        if job.partial.is_some() {
            return Err(
                "Partial exchange storage cleanup remains owned; retry the same launch job.".into(),
            );
        }
        let outcome = match &job.status {
            NativeWorkStatus::Ready if !self.cancelled.load(Ordering::Acquire) => {
                LaunchOutcome::Ready(
                    job.owner
                        .take()
                        .ok_or("The ready exchange lost its retained owner.")?,
                )
            }
            NativeWorkStatus::Ready | NativeWorkStatus::Failed { .. } => {
                let reason = if self.cancelled.load(Ordering::Acquire) {
                    "The exchange launch was cancelled.".into()
                } else {
                    job.error
                        .clone()
                        .unwrap_or_else(|| "The exchange launch failed.".into())
                };
                if let Some(owner) = &job.owner {
                    owner
                        .runtime()
                        .route_guard
                        .active
                        .store(false, Ordering::Release);
                }
                LaunchOutcome::Failed {
                    owner: job.owner.take(),
                    reason,
                }
            }
            _ => return Err("The exchange launch has no completed result to adopt.".into()),
        };
        job.status = NativeWorkStatus::Taken;
        Ok(outcome)
    }
}

/// Worker-only diagnostic prep (never called by exchange launch); caller retains owner through
/// startup errors and settle.
/// Uses session base-directory policy rather than a bus env address or caller-selected root, and
/// starts no service.
pub(super) fn prepare_diagnostic(request: RequestId) -> io::Result<OwnedProvider> {
    if !request.valid() {
        return Err(refused("The diagnostic launch has no exact identity."));
    }
    let (path, _) = recovery_base()?;
    Ok(OwnedProvider::new(LaunchSpec::prepare(&path, request)?))
}

/// Fixed application state only; callers receive a held verified directory.
pub(super) fn recovery_base() -> io::Result<(PathBuf, File)> {
    let uid = unprivileged_account(&fs::read_to_string("/proc/self/status")?)?;
    let path = seeddesk_app_services::homes::Home::State
        .app_directory("seeddesk-settings")
        .ok_or_else(|| refused("The Settings state directory is unavailable."))?
        .join("obex");
    let directory = prepare_fixed_directory(&path, uid)?;
    Ok((path, directory))
}

fn prepare_fixed_directory(path: &Path, uid: u32) -> io::Result<File> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return Err(refused(
            "The Settings state path is not an ordinary absolute directory.",
        ));
    }
    let directory = prepare_fixed_directory_below(
        absolute_directory(Path::new("/"))?,
        path.strip_prefix("/")
            .expect("ordinary absolute path checked"),
        uid,
    )?;
    if FileIdentity::of(&absolute_directory(path)?.metadata()?)
        != FileIdentity::of(&directory.metadata()?)
    {
        return Err(refused(
            "The Settings state directory changed during preparation.",
        ));
    }
    Ok(directory)
}

/// The same nofollow component walk, starting from an actual held directory.
/// Production always supplies `/`; fixtures can supply their private root
/// without pretending the namespace's unmapped host root belongs to root.
fn prepare_fixed_directory_below(mut directory: File, path: &Path, uid: u32) -> io::Result<File> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(refused(
                "The Settings state path is not an ordinary relative directory.",
            ));
        };
        let metadata = directory.metadata()?;
        let mode = metadata.mode();
        if (metadata.uid() != 0 && metadata.uid() != uid)
            || (mode & 0o022 != 0 && !(metadata.uid() == 0 && mode & 0o1000 != 0))
        {
            return Err(refused(
                "The Settings state parent can be replaced by another account.",
            ));
        }
        directory = match directory_at(&directory, name) {
            Ok(next) => next,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match mkdirat(&directory, name, Mode::from_raw_mode(0o700)) {
                    Ok(()) => {
                        let next = directory_at(&directory, name)?;
                        if next.metadata()?.uid() != uid {
                            return Err(refused("The new Settings state directory changed owner."));
                        }
                        fchmod(&next, Mode::from_raw_mode(0o700))?;
                        next
                    }
                    Err(rustix::io::Errno::EXIST) => directory_at(&directory, name)?,
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error),
        };
    }
    private_directory(&directory, uid, 0o700)?;
    Ok(directory)
}

/// The diagnostic connection exports only a reject-all Agent. It cannot
/// expose its D-Bus connection or mint an OwnedRoute for transfer methods.
pub(super) struct DiagnosticAgent {
    connection: dbus::Connection,
    provider: ProviderId,
    guard: Arc<RouteGuard>,
    handler: RejectAll,
    registered: bool,
}

struct RejectAll {
    owner: String,
    released: bool,
}
impl dbus::CallHandler for RejectAll {
    fn handle(&mut self, request: &dbus::Message) -> Option<dbus::Message> {
        if request.member.as_deref() == Some("AuthorizePush") {
            return Some(dbus::Message::error_to(
                request,
                "org.bluez.obex.Error.Rejected",
                "This sessionless diagnostic does not accept files.",
            ));
        }
        if request.sender.as_deref() == Some(self.owner.as_str())
            && request.path.as_deref() == Some("/org/seeddesk/Settings/ObexCostAgent")
            && request.interface.as_deref() == Some("org.bluez.obex.Agent1")
            && request.body.is_empty()
            && matches!(request.member.as_deref(), Some("Cancel" | "Release"))
        {
            self.released |= request.member.as_deref() == Some("Release");
            return Some(dbus::Message::reply_to(request));
        }
        Some(dbus::Message::error_to(
            request,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "This diagnostic implements only a rejecting OBEX Agent.",
        ))
    }
}

impl DiagnosticAgent {
    fn call_agent_manager(&mut self, member: &str, invalid_err: &str) -> Result<(), String> {
        let reply = self
            .connection
            .call_with_timeout(
                dbus::Message::call(
                    &self.provider.unique_owner,
                    "/org/bluez/obex",
                    "org.bluez.obex.AgentManager1",
                    member,
                    vec![dbus::Value::ObjectPath(
                        "/org/seeddesk/Settings/ObexCostAgent".into(),
                    )],
                ),
                &mut self.handler,
                std::time::Duration::from_secs(5),
            )
            .map_err(|error| error.to_string())?;
        if reply.sender.as_deref() != Some(self.provider.unique_owner.as_str())
            || !reply.body.is_empty()
        {
            return Err(invalid_err.into());
        }
        Ok(())
    }

    pub(super) fn register(&mut self) -> Result<(), String> {
        self.live()?;
        self.call_agent_manager(
            "RegisterAgent",
            "The diagnostic Agent registration receipt is invalid.",
        )?;
        self.registered = true;
        Ok(())
    }

    pub(super) fn poll(&mut self, timeout: std::time::Duration) -> Result<(), String> {
        use dbus::CallHandler;
        self.live()?;
        if let Some(message) = self
            .connection
            .wait_for_message(timeout)
            .map_err(|error| error.to_string())?
        {
            if message.kind == dbus::MESSAGE_TYPE_METHOD_CALL {
                if let Some(reply) = self.handler.handle(&message) {
                    self.connection
                        .send(reply)
                        .map_err(|error| error.to_string())?;
                }
            } else if let Some((old, new)) = owner_change(&message, "org.bluez.obex")? {
                if old == self.provider.unique_owner && new != old {
                    return Err("The diagnostic provider lost its bus name.".into());
                }
            }
        }
        self.live()
    }

    pub(super) fn unregister(&mut self) -> Result<(), String> {
        self.live()?;
        if !self.registered {
            return Ok(());
        }
        self.call_agent_manager(
            "UnregisterAgent",
            "The diagnostic Agent unregistration receipt is invalid.",
        )?;
        self.registered = false;
        Ok(())
    }

    fn live(&self) -> Result<(), String> {
        if !self.guard.active.load(Ordering::Acquire) || self.handler.released {
            return Err("The diagnostic provider/Agent has ended.".into());
        }
        Ok(())
    }
}

/// The native owner keeps both authenticated subscribed streams. These are
/// lifecycle observations, not restored file/destination/consent authority.
struct AdmissionMonitor {
    system: dbus::asynchronous::Channel,
    private: dbus::asynchronous::Channel,
    bluez: ServiceBinding,
    provider: ProviderId,
    initial_private: bool,
}

impl AdmissionMonitor {
    fn poll(&mut self) -> Result<(), String> {
        for message in self.system.receive().map_err(|error| error.to_string())? {
            if owner_change(&message, "org.bluez")?.is_some() {
                return Err(
                    "The selected system Bluetooth service changed during the exchange.".into(),
                );
            }
        }
        let mut reject = RejectAll {
            owner: self.provider.unique_owner.clone(),
            released: false,
        };
        for message in self.private.receive().map_err(|error| error.to_string())? {
            if let Some((old, new)) = owner_change(&message, "org.bluez.obex")? {
                if !self.initial_private || !old.is_empty() || new != self.provider.unique_owner {
                    return Err(
                        "The exclusively owned OBEX service changed during the exchange.".into(),
                    );
                }
            }
            if message.kind == dbus::MESSAGE_TYPE_METHOD_CALL && message.expects_reply() {
                if let Some(reply) = dbus::CallHandler::handle(&mut reject, &message) {
                    self.private
                        .send(reply)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
        self.initial_private = false;
        if reject.released {
            return Err("The owned OBEX control endpoint was released.".into());
        }
        self.private.flush().map_err(|error| error.to_string())
    }
}

fn bus_call(member: &str, body: Vec<dbus::Value>) -> dbus::Message {
    dbus::Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        member,
        body,
    )
}

fn add_owner_match(
    connection: &mut dbus::Connection,
    service: &str,
    budget: std::time::Duration,
) -> Result<(), String> {
    let rule = format!(
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{service}'"
    );
    connection
        .call_with_timeout(
            bus_call("AddMatch", vec![dbus::Value::Str(rule)]),
            &mut dbus::NoCalls,
            budget,
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn verify_bus_identity(
    connection: &mut dbus::Connection,
    service: &str,
    bus_id: &str,
    owner: &str,
    budget: std::time::Duration,
    mismatch_err: &str,
    mut after_each: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    for (member, body, expected) in [
        ("GetId", Vec::new(), bus_id),
        (
            "GetNameOwner",
            vec![dbus::Value::Str(service.into())],
            owner,
        ),
    ] {
        let reply = connection
            .call_with_timeout(bus_call(member, body), &mut dbus::NoCalls, budget)
            .map_err(|error| error.to_string())?;
        if reply.sender.as_deref() != Some("org.freedesktop.DBus")
            || reply.body.as_slice() != [dbus::Value::Str(expected.into())]
        {
            return Err(mismatch_err.into());
        }
        after_each()?;
    }
    Ok(())
}

fn verify_child_dbus_pid(
    connection: &mut dbus::Connection,
    child: &mut OwnedChild,
    target: &str,
    handler: &mut dyn dbus::CallHandler,
    budget: std::time::Duration,
    exited_err: &str,
    mismatch_err: &str,
) -> Result<(), String> {
    if child
        .try_wait()
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err(exited_err.into());
    }
    let expected_pid = child.id();
    let reply = connection
        .call_with_timeout(
            bus_call(
                "GetConnectionUnixProcessID",
                vec![dbus::Value::Str(target.into())],
            ),
            handler,
            budget,
        )
        .map_err(|error| error.to_string())?;
    if reply.sender.as_deref() != Some("org.freedesktop.DBus")
        || reply.body.as_slice() != [dbus::Value::U32(expected_pid)]
        || child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_some()
    {
        return Err(mismatch_err.into());
    }
    Ok(())
}

pub(super) fn owner_change<'a>(
    message: &'a dbus::Message,
    service: &str,
) -> Result<Option<(&'a str, &'a str)>, String> {
    if message.kind != dbus::MESSAGE_TYPE_SIGNAL
        || message.sender.as_deref() != Some("org.freedesktop.DBus")
        || message.interface.as_deref() != Some("org.freedesktop.DBus")
        || message.member.as_deref() != Some("NameOwnerChanged")
        || message.path.as_deref() != Some("/org/freedesktop/DBus")
    {
        return Ok(None);
    }
    match message.body.as_slice() {
        [dbus::Value::Str(name), dbus::Value::Str(old), dbus::Value::Str(new)]
            if name == service =>
        {
            Ok(Some((old, new)))
        }
        [dbus::Value::Str(_), dbus::Value::Str(_), dbus::Value::Str(_)] => Ok(None),
        _ => Err("The native bus supplied an invalid owner-change observation.".into()),
    }
}

struct Runtime {
    spec: Arc<LaunchSpec>,
    bus: Option<OwnedChild>,
    bus_stdout: Option<ChildStdout>,
    bus_exit: Option<ExitStatus>,
    daemon: Option<OwnedChild>,
    daemon_exit: Option<ExitStatus>,
    provider: Option<ProviderId>,
    bound_provider: Option<ProviderId>,
    profile: ProfileReadiness,
    started: bool,
    daemon_attempted: bool,
    route_guard: Arc<RouteGuard>,
    staged: RefCell<BTreeSet<(TransferId, u32)>>,
    unadmitted: RefCell<UnadmittedReservations>,
    scaffold_removed: bool,
    profile_reader: Option<ProfileReader>,
    private_bus_id: Option<String>,
    admission: Option<AdmissionMonitor>,
    preparations: RefCell<Vec<StagePreparation>>,
    preparation_active: Arc<AtomicUsize>,
    recovery_handoff: Option<super::recovery::RecoveryHandoff>,
    stop: Option<ProviderStop>,
    finalization: Option<ProviderFinalization>,
    closes: RefCell<Vec<ClosePreparation>>,
    native_pending: Arc<AtomicUsize>,
}

impl OwnedProvider {
    /// Entirely finite-worker work, before any live Agent exists. The job
    /// already owns self, including every partial native-launch failure.
    fn admit_exchange(
        &mut self,
        expected: &ServiceBinding,
        cancelled: &AtomicBool,
        cancellation: &wait::Signal,
    ) -> Result<(), String> {
        use std::time::{Duration, Instant};
        let budget = Duration::from_secs(5);
        let check_cancel = || {
            if cancelled.load(Ordering::Acquire) {
                Err("The exchange launch was cancelled.".to_owned())
            } else {
                Ok(())
            }
        };
        check_cancel()?;
        let mut system =
            dbus::Connection::connect_with_timeout(Path::new(dbus::SYSTEM_BUS_PATH), budget)
                .map_err(|error| error.to_string())?;
        add_owner_match(&mut system, "org.bluez", budget)?;
        verify_bus_identity(
            &mut system,
            "org.bluez",
            &expected.bus_id,
            &expected.owner,
            budget,
            "The fixed system bus no longer has the selected BlueZ identity.",
            check_cancel,
        )?;
        let control = self.start_controlled(Some(cancelled))?;
        let provider = self.provider_id()?;
        let runtime = self.runtime_mut();
        runtime.admission = Some(AdmissionMonitor {
            system: dbus::asynchronous::Channel::new(system).map_err(|error| error.to_string())?,
            private: dbus::asynchronous::Channel::new(control.connection)
                .map_err(|error| error.to_string())?,
            bluez: expected.clone(),
            provider: provider.clone(),
            initial_private: true,
        });
        check_cancel()?;
        runtime
            .spec
            .probe_guard()
            .map_err(|error| error.to_string())?;
        // Subscribe and clear edge flags before each recheck to avoid missed wakeups.
        let profile_changed = runtime
            .profile_reader
            .as_ref()
            .ok_or("The owned profile reader is missing.")?
            .changed
            .subscribe()
            .map_err(|error| error.to_string())?;
        let launch_cancelled = cancellation
            .subscribe()
            .map_err(|error| error.to_string())?;
        let deadline = Instant::now() + budget;
        loop {
            profile_changed.clear().map_err(|error| error.to_string())?;
            launch_cancelled
                .clear()
                .map_err(|error| error.to_string())?;
            check_cancel()?;
            self.poll_admission_inner(false)?;
            let log = self.profile_log();
            match log.state {
                ProfileLogState::RegisteredCandidate if !log.ended => break,
                ProfileLogState::Collision => {
                    return Err("Another provider already owns the OBEX push profile.".into())
                }
                ProfileLogState::Failed | ProfileLogState::Lost => {
                    return Err(
                        "The installed OBEX provider failed or lost its profile registration."
                            .into(),
                    )
                }
                _ if log.ended => {
                    return Err("The owned provider's profile observation stream ended.".into())
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err("The owned OBEX provider supplied no successful local profile registration within the startup budget.".into());
            }
            let monitor = self
                .runtime()
                .admission
                .as_ref()
                .ok_or("The owned admission monitor is missing.")?;
            if monitor.system.has_buffered_message() || monitor.private.has_buffered_message() {
                continue;
            }
            let mut interests = vec![
                (profile_changed.as_fd(), wait::Interest::Readable),
                (launch_cancelled.as_fd(), wait::Interest::Readable),
                (monitor.system.as_fd(), wait::Interest::Readable),
                (monitor.private.as_fd(), wait::Interest::Readable),
            ];
            if monitor.private.wants_write() {
                interests.push((monitor.private.as_fd(), wait::Interest::Writable));
            }
            if monitor.system.wants_write() {
                interests.push((monitor.system.as_fd(), wait::Interest::Writable));
            }
            let bound = || {
                deadline
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero())
            };
            wait::first_ready(&interests, &bound).map_err(|error| error.to_string())?;
        }
        self.observe_profile(
            &provider,
            ProfileReadiness::Registered {
                bluez: expected.clone(),
            },
        )
        .map_err(|error| error.to_string())?;
        self.poll_admission_inner(true)
    }

    /// Actor-safe: bounded nonblocking channel reads and OwnedChild::try_wait,
    /// without filesystem observation, launch, joins or synchronous D-Bus calls.
    pub(super) fn poll_admission(&mut self) -> Result<(), String> {
        let result = self.poll_admission_inner(true);
        if let Err(reason) = &result {
            self.runtime_mut().revoke_route(reason.clone(), false, true);
        }
        result
    }

    fn poll_admission_inner(&mut self, require_profile: bool) -> Result<(), String> {
        let runtime = self.runtime_mut();
        if !runtime.route_guard.active.load(Ordering::Acquire) {
            return Err("The owned exchange was revoked.".into());
        }
        for child in [&mut runtime.bus, &mut runtime.daemon] {
            if child
                .as_mut()
                .ok_or("The native process owner is missing.")?
                .try_wait()
                .map_err(|error| error.to_string())?
                .is_some()
            {
                return Err("An owned native process exited.".into());
            }
        }
        let monitor = runtime
            .admission
            .as_mut()
            .ok_or("The native exchange has no checked owner monitor.")?;
        monitor.poll()?;
        let Some(log) = runtime
            .profile_reader
            .as_ref()
            .ok_or("The native profile reader is missing.")?
            .try_snapshot()
        else {
            // The reader owns only bounded parsing under this lock. The
            // live actor retries observation next turn without waiting.
            return Ok(());
        };
        if log.ended
            || matches!(
                log.state,
                ProfileLogState::Collision | ProfileLogState::Failed | ProfileLogState::Lost
            )
            || (require_profile && log.state != ProfileLogState::RegisteredCandidate)
        {
            return Err(
                "The native profile registration observation is not live and successful.".into(),
            );
        }
        Ok(())
    }

    pub(super) fn new(spec: LaunchSpec) -> Self {
        let route_guard = Arc::new(RouteGuard {
            launch: spec.launch,
            active: AtomicBool::new(true),
            workers: AtomicUsize::new(0),
        });
        Self {
            runtime: Some(Runtime {
                spec: Arc::new(spec),
                bus: None,
                bus_stdout: None,
                bus_exit: None,
                daemon: None,
                daemon_exit: None,
                provider: None,
                bound_provider: None,
                profile: ProfileReadiness::Pending,
                started: false,
                daemon_attempted: false,
                route_guard,
                staged: RefCell::new(BTreeSet::new()),
                unadmitted: RefCell::new(UnadmittedReservations::default()),
                scaffold_removed: false,
                profile_reader: None,
                private_bus_id: None,
                admission: None,
                preparations: RefCell::new(Vec::new()),
                preparation_active: Arc::new(AtomicUsize::new(0)),
                recovery_handoff: None,
                stop: None,
                finalization: None,
                closes: RefCell::new(Vec::new()),
                native_pending: Arc::new(AtomicUsize::new(0)),
            }),
        }
    }

    fn runtime(&self) -> &Runtime {
        self.runtime
            .as_ref()
            .expect("runtime remains until retirement")
    }

    fn runtime_mut(&mut self) -> &mut Runtime {
        self.runtime
            .as_mut()
            .expect("runtime remains until retirement")
    }

    pub(super) fn start_bus(&mut self) -> io::Result<()> {
        let runtime = self.runtime_mut();
        if runtime.bus.is_some()
            || runtime.started
            || !runtime.route_guard.active.load(Ordering::Acquire)
        {
            return Err(refused("The owned Bluetooth bus was already started."));
        }
        runtime.spec.probe_guard()?;
        let image = InstalledImage::open(BUS_EXECUTABLE)?;
        runtime.bus = Some(OwnedChild::spawn(runtime.spec.bus_command().command()?)?);
        runtime.bus_stdout = runtime.bus.as_mut().and_then(OwnedChild::take_stdout);
        if runtime.bus_stdout.is_none() {
            return Err(io::Error::other("The owned bus has no readiness pipe."));
        }
        image.verify_child(
            runtime
                .bus
                .as_mut()
                .expect("child retained before inspection"),
        )?;
        Ok(())
    }

    /// On-request sessionless diagnostic only. No radio operation or receive
    /// approval is implemented by its returned reject-all connection. Errors
    /// keep all native handles in self; call settle before ending the helper.
    pub(super) fn start_diagnostic(&mut self) -> Result<DiagnosticAgent, String> {
        self.start_controlled(None)
    }

    fn start_controlled(
        &mut self,
        cancelled: Option<&AtomicBool>,
    ) -> Result<DiagnosticAgent, String> {
        use std::time::{Duration, Instant};
        let check_cancel = || {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                Err("The exchange launch was cancelled.".to_owned())
            } else {
                Ok(())
            }
        };
        check_cancel()?;
        self.start_bus().map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let runtime = self.runtime_mut();
        let stdout = runtime
            .bus_stdout
            .as_mut()
            .ok_or("The owned bus readiness pipe is missing.")?;
        let bound = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
        };
        if !dbus::daemon_listening(stdout, &bound) {
            return Err("The owned private bus did not report readiness.".into());
        }
        let mut connection =
            dbus::Connection::connect_with_timeout(&runtime.spec.socket, Duration::from_secs(5))
                .map_err(|error| error.to_string())?;
        connection
            .set_write_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let budget = Duration::from_secs(5);
        add_owner_match(&mut connection, "org.bluez.obex", budget)?;
        let bus_id = connection
            .call_with_timeout(bus_call("GetId", Vec::new()), &mut dbus::NoCalls, budget)
            .map_err(|error| error.to_string())?;
        if bus_id.sender.as_deref() != Some("org.freedesktop.DBus") {
            return Err("The private bus identity receipt has an unexpected sender.".into());
        }
        let [dbus::Value::Str(bus_id)] = bus_id.body.as_slice() else {
            return Err("The diagnostic bus supplied no identity.".into());
        };
        if bus_id.len() != 32 || !bus_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("The diagnostic bus identity is invalid.".into());
        }
        runtime.private_bus_id = Some(bus_id.clone());
        let bus = runtime
            .bus
            .as_mut()
            .ok_or("The retained private bus process is missing.")?;
        verify_child_dbus_pid(
            &mut connection,
            bus,
            "org.freedesktop.DBus",
            &mut dbus::NoCalls,
            budget,
            "The private bus exited during identity binding.",
            "The authenticated private bus does not match the retained child.",
        )?;
        let address = runtime.spec.address.clone();
        check_cancel()?;
        self.start_provider(&address)
            .map_err(|error| error.to_string())?;
        let mut handler = RejectAll {
            owner: String::new(),
            released: false,
        };
        let deadline = Instant::now() + budget;
        let owner = loop {
            check_cancel()?;
            let reply = connection
                .call_with_timeout(
                    bus_call(
                        "GetNameOwner",
                        vec![dbus::Value::Str("org.bluez.obex".into())],
                    ),
                    &mut handler,
                    deadline.saturating_duration_since(Instant::now()),
                )
                .and_then(|reply| {
                    if reply.sender.as_deref() != Some("org.freedesktop.DBus") {
                        Err(dbus::Error::Protocol(
                            "The private owner receipt has an unexpected sender.".into(),
                        ))
                    } else {
                        Ok(reply.body)
                    }
                });
            match reply {
                Ok(body) => match body.as_slice() {
                    [dbus::Value::Str(owner)] => break owner.clone(),
                    _ => return Err("The owned provider name receipt is invalid.".into()),
                },
                Err(error)
                    if error.remote_name() == Some("org.freedesktop.DBus.Error.NameHasNoOwner") => {
                }
                Err(error) => return Err(error.to_string()),
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or("The diagnostic provider did not acquire its name.")?;
            let message = connection
                .wait_for_message(remaining)
                .map_err(|error| error.to_string())?
                .ok_or("The diagnostic provider did not acquire its name.")?;
            if message.kind == dbus::MESSAGE_TYPE_METHOD_CALL {
                use dbus::CallHandler;
                if let Some(reply) = handler.handle(&message) {
                    connection.send(reply).map_err(|error| error.to_string())?;
                }
            }
            // The next query reconciles the subscribed signal; a signal's
            // payload alone never establishes the provider's current owner.
        };
        let provider = ProviderId {
            bus_epoch: self.runtime().spec.launch.serial,
            unique_owner: owner,
        };
        let process = self
            .runtime_mut()
            .daemon
            .as_mut()
            .ok_or("The diagnostic provider child is missing.")?;
        verify_child_dbus_pid(
            &mut connection,
            process,
            &provider.unique_owner,
            &mut handler,
            budget,
            "The diagnostic provider exited during binding.",
            "The diagnostic bus owner does not match the retained child observation.",
        )?;
        self.observe_owner(provider.clone())
            .map_err(|error| error.to_string())?;
        handler.owner = provider.unique_owner.clone();
        Ok(DiagnosticAgent {
            connection,
            provider,
            handler,
            registered: false,
            guard: Arc::clone(&self.runtime().route_guard),
        })
    }

    /// The transport first confirms a connection to this exact bus address.
    /// Neither that observation nor successful spawn establishes OPP readiness.
    pub(super) fn start_provider(&mut self, connected_bus: &str) -> io::Result<()> {
        let runtime = self.runtime_mut();
        if connected_bus != runtime.spec.bus_address()
            || connected_bus != bus_address(&runtime.spec.socket)
            || runtime.started
            || !runtime.route_guard.active.load(Ordering::Acquire)
        {
            return Err(refused(
                "The Bluetooth launch does not match its private bus.",
            ));
        }
        let bus = runtime
            .bus
            .as_mut()
            .ok_or_else(|| refused("The private Bluetooth bus has not started."))?;
        if bus.try_wait()?.is_some() {
            return Err(refused(
                "The private Bluetooth bus ended before provider launch.",
            ));
        }
        runtime.spec.probe_guard()?;
        let image = InstalledImage::open_provider()?;
        let command = runtime.spec.provider_command(image.executable)?.command()?;
        runtime.daemon_attempted = true;
        runtime.daemon = Some(OwnedChild::spawn(command)?);
        runtime.started = true;
        let daemon = runtime.daemon.as_mut().expect("owned daemon was retained");
        let pid = daemon.id();
        let stderr = daemon
            .take_stderr()
            .ok_or_else(|| io::Error::other("The owned provider has no diagnostic log pipe."))?;
        runtime.profile_reader = Some(ProfileReader::start(stderr, pid)?);
        image.verify_child(daemon)?;
        Ok(())
    }

    pub(super) fn observe_owner(&mut self, provider: ProviderId) -> io::Result<()> {
        if !provider.valid() {
            return Err(refused("The Bluetooth provider has no valid bus identity."));
        }
        let runtime = self.runtime_mut();
        if !runtime.route_guard.active.load(Ordering::Acquire) {
            return Err(refused("The owned Bluetooth launch has already ended."));
        }
        if runtime
            .bound_provider
            .as_ref()
            .is_some_and(|bound| bound != &provider)
        {
            runtime.revoke_route(
                "The exclusively owned Bluetooth provider was replaced.",
                true,
                false,
            );
            return Err(refused(
                "The exclusively owned Bluetooth provider was replaced.",
            ));
        }
        if runtime.provider.as_ref() != Some(&provider) {
            runtime.profile = ProfileReadiness::Pending;
        }
        runtime.bound_provider = Some(provider.clone());
        runtime.provider = Some(provider);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn observe_owner_lost(&mut self, provider: &ProviderId) {
        let runtime = self.runtime_mut();
        if runtime.provider.as_ref() == Some(provider) {
            runtime.revoke_route("The Bluetooth provider disconnected.", true, false);
        }
    }

    pub(super) fn observe_profile(
        &mut self,
        provider: &ProviderId,
        profile: ProfileReadiness,
    ) -> io::Result<()> {
        let runtime = self.runtime_mut();
        if runtime.provider.as_ref() != Some(provider)
            || matches!(&profile, ProfileReadiness::Registered { bluez }
                if !bluez.valid() || !runtime.admission.as_ref().is_some_and(|monitor|
                    &monitor.bluez == bluez && &monitor.provider == provider))
        {
            return Err(refused(
                "The Bluetooth profile observation belongs to another provider.",
            ));
        }
        runtime.profile = profile;
        Ok(())
    }

    pub(super) fn readiness(&self) -> ReceiveUnavailable {
        let runtime = self.runtime();
        ReceiveUnavailable {
            provider: runtime.provider.clone(),
            profile: runtime.profile.clone(),
            missing_evidence: if self.admitted() { &[] } else { EVIDENCE_GAPS },
        }
    }

    pub(super) fn profile_log(&self) -> ProfileLog {
        self.runtime()
            .profile_reader
            .as_ref()
            .map_or_else(ProfileLog::default, ProfileReader::snapshot)
    }

    pub(super) fn trusted_route(&self) -> Result<OwnedRoute, ReceiveUnavailable> {
        let runtime = self.runtime();
        if !self.admitted() {
            return Err(self.readiness());
        }
        let Some(bus_id) = &runtime.private_bus_id else {
            return Err(self.readiness());
        };
        let Some(provider) = &runtime.provider else {
            return Err(self.readiness());
        };
        Ok(OwnedRoute {
            guard: Arc::clone(&runtime.route_guard),
            socket: runtime.spec.socket.clone(),
            provider: provider.clone(),
            bus_id: bus_id.clone(),
        })
    }

    fn admitted(&self) -> bool {
        let runtime = self.runtime();
        let Some(log) = runtime
            .profile_reader
            .as_ref()
            .and_then(ProfileReader::try_snapshot)
        else {
            return false;
        };
        runtime.route_guard.active.load(Ordering::Acquire)
            && runtime.bus.is_some() && runtime.daemon.is_some()
            && runtime.started && runtime.daemon_attempted
            && log.state == ProfileLogState::RegisteredCandidate && !log.ended
            && runtime.admission.as_ref().is_some_and(|monitor|
                runtime.provider.as_ref() == Some(&monitor.provider)
                && matches!(&runtime.profile, ProfileReadiness::Registered { bluez } if bluez == &monitor.bluez))
    }

    #[cfg(test)]
    pub(super) fn connect(&mut self) -> Result<dbus::Connection, String> {
        let route = self
            .trusted_route()
            .map_err(|_| "The owned Bluetooth provider route has not been verified.".to_owned())?;
        route.connect_worker()
    }

    pub(super) fn provider_id(&self) -> Result<ProviderId, String> {
        self.runtime()
            .provider
            .clone()
            .ok_or_else(|| "The owned Bluetooth provider is not connected.".into())
    }

    pub(super) fn settle(&mut self) -> Result<(), String> {
        self.runtime_mut()
            .settle()
            .map_err(|error| error.to_string())
    }

    /// This evidence never claims that BlueZ processed profile-owner loss.
    pub(super) fn settlement(&self) -> Settlement {
        let runtime = self.runtime();
        Settlement {
            daemon_exit: runtime.daemon_exit,
            bus_exit: runtime.bus_exit,
            scaffold_removed: runtime.scaffold_removed,
            profile_release: ProfileRelease::Unproven,
        }
    }

    pub(super) fn terminal_observation(
        &self,
        actor: RequestId,
    ) -> Result<ProviderSettlement, String> {
        let runtime = self.runtime();
        if actor != runtime.spec.launch
            || (!runtime.scaffold_removed && runtime.recovery_handoff.is_none())
            || runtime.bus.is_some()
            || runtime.daemon.is_some()
            || runtime.preparation_active.load(Ordering::Acquire) != 0
            || runtime.native_pending.load(Ordering::Acquire) != 0
            || runtime.admission.is_some()
            || !runtime.staged.borrow().is_empty()
        {
            return Err("Owned native/storage cleanup is not finalized.".into());
        }
        Ok(ProviderSettlement {
            actor,
            provider: runtime.bound_provider.clone(),
            profile: if runtime.daemon_attempted {
                ProfileFinalization::Unconfirmed { reason: "The stock provider has no explicit profile-unregister acknowledgment; owned native cleanup finished after a daemon launch attempt.".into() }
            } else {
                ProfileFinalization::NotAcquired
            },
        })
    }

    pub(super) fn diagnostic_identity(&self) -> DiagnosticIdentity {
        let runtime = self.runtime();
        DiagnosticIdentity {
            launch: runtime.spec.launch,
            scope: runtime.spec.scope_identity,
            root: runtime.spec.root.identity,
            private_root: runtime.spec.root.path.clone(),
            private_bus_id: runtime.private_bus_id.clone(),
            provider: runtime.provider.clone(),
            bus_pid: runtime.bus.as_ref().map(OwnedChild::id),
            daemon_pid: runtime.daemon.as_ref().map(OwnedChild::id),
        }
    }

    #[cfg(test)]
    pub(super) fn stage(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
    ) -> io::Result<ReceiveStage> {
        // Synchronous worker/test convenience only. Agent dispatch uses the
        // sealed preparation job and approve_prepared instead.
        let preparation = self.prepare_stage(offer, destination)?;
        preparation.run().map_err(|reason| refused(&reason))?;
        self.take_prepared(offer, destination, &preparation)
    }

    pub(super) fn prepare_stage(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
    ) -> io::Result<StagePreparation> {
        if !super::recovery::valid_destination(destination) {
            return Err(refused("The receive destination is invalid."));
        }
        let runtime = self.runtime();
        if runtime.provider.as_ref() != Some(&offer.transfer.provider)
            || !runtime.route_guard.active.load(Ordering::Acquire)
        {
            return Err(refused(
                "The receive offer belongs to another Bluetooth provider.",
            ));
        }
        let key = (offer.transfer.clone(), offer.authorization_serial);
        if runtime.staged.borrow().contains(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "This exact authorization already reserved a stage.",
            ));
        }
        if runtime.preparations.borrow().iter().any(|preparation| {
            preparation.1.transfer == offer.transfer
                && preparation.1.authorization_serial == offer.authorization_serial
        }) {
            return Err(refused(
                "This authorization already owns a retained preparation job.",
            ));
        }
        let job = PreparationJob {
            root: Some(runtime.spec.root.try_clone()?),
            scope: Some(runtime.spec.scope.try_clone()?),
            recovery: Arc::clone(&runtime.spec.recovery),
            launch: runtime.spec.launch,
            offer: offer.clone(),
            destination: destination.clone(),
            status: PreparationStatus::Pending,
            stage: None,
            cleaning: None,
            retained: RefCell::new(UnadmittedReservations::default()),
            count: NativeWorkCount::new(&runtime.preparation_active),
        };
        let preparation = StagePreparation(Arc::new(Mutex::new(job)), Arc::new(offer.clone()));
        runtime.preparations.borrow_mut().push(preparation.clone());
        Ok(preparation)
    }

    pub(super) fn take_prepared(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
        preparation: &StagePreparation,
    ) -> io::Result<ReceiveStage> {
        let runtime = self.runtime();
        if !runtime.route_guard.active.load(Ordering::Acquire)
            || runtime.provider.as_ref() != Some(&offer.transfer.provider)
        {
            return Err(refused("The receive preparation's provider has ended."));
        }
        let (mut job, key) =
            runtime.lock_ready_preparation(offer, destination, preparation, false)?;
        runtime.staged.borrow_mut().insert(key);
        job.status = PreparationStatus::Taken;
        Ok(job.stage.take().expect("stage was validated"))
    }

    pub(super) fn receive_root(&self) -> &Path {
        &self.runtime().spec.root.path
    }

    /// Consume only the sealed storage-worker receipt in the Agent loop. The
    /// private root/namespace evidence remains a separate operational fence.
    pub(super) fn prepared_filename<'a>(
        &self,
        stage: &'a ReceiveStage,
        destination: &Destination,
    ) -> io::Result<&'a Path> {
        let runtime = self.runtime();
        if !runtime.route_guard.active.load(Ordering::Acquire)
            || stage.launch != runtime.spec.launch
            || runtime.provider.as_ref() != Some(&stage.offer.transfer.provider)
        {
            return Err(refused(
                "The receive stage belongs to an ended or different provider.",
            ));
        }
        stage
            .ticket
            .as_ref()
            .ok_or_else(|| refused("Receive custody is not durable."))?
            .matches_cached(stage, destination)?;
        Ok(&stage.path)
    }

    /// Worker-only diagnostic validation; this performs filesystem I/O.
    #[cfg(test)]
    pub(super) fn authorize_stage<'a>(
        &self,
        stage: &'a ReceiveStage,
        destination: &Destination,
    ) -> io::Result<&'a Path> {
        let path = self.prepared_filename(stage, destination)?;
        self.runtime().spec.verify()?;
        stage.verify()?;
        let parent = absolute_directory(
            path.parent()
                .ok_or_else(|| refused("The stage has no private parent."))?,
        )?;
        if FileIdentity::of(&parent.metadata()?) != stage.directory_identity {
            return Err(refused("The provider-visible receive directory changed."));
        }
        stage.identity.at(&parent, OsStr::new(PAYLOAD))?;
        Ok(path)
    }

    pub(super) fn owns_route(&self, route: &OwnedRoute) -> bool {
        Arc::ptr_eq(&self.runtime().route_guard, &route.guard)
    }

    pub(super) fn prepare_terminal_close(
        &self,
        stage: Box<ReceiveStage>,
        evidence: &super::receive::StreamClosed,
    ) -> Result<ClosePreparation, (Box<ReceiveStage>, String)> {
        if !evidence.matches(self.runtime().spec.launch, &stage.offer) {
            return Err((
                stage,
                "The terminal witness belongs to another receive attempt.".into(),
            ));
        }
        let closure = ClosureEvidence::AuthorizedTerminal {
            authorization_serial: stage.offer.authorization_serial,
            failed: evidence.failed(),
        };
        self.prepare_close(stage, closure)
    }

    pub(super) fn validate_reaped(&self, reaped: &ProviderReaped) -> Result<(), String> {
        let runtime = self.runtime();
        if !Arc::ptr_eq(&reaped.guard, &runtime.route_guard)
            || reaped.launch != runtime.spec.launch
            || reaped.scope != runtime.spec.scope_identity
            || reaped.provider != runtime.bound_provider
            || runtime.daemon_exit != reaped.daemon_exit
            || !runtime
                .stop
                .as_ref()
                .is_some_and(|stop| stop.status() == NativeWorkStatus::Taken)
        {
            return Err(
                "The native reap receipt belongs to another or unfinished provider launch.".into(),
            );
        }
        Ok(())
    }

    pub(super) fn prepare_reaped_close(
        &self,
        stage: Box<ReceiveStage>,
        reaped: &ProviderReaped,
    ) -> Result<ClosePreparation, (Box<ReceiveStage>, String)> {
        if let Err(reason) = self.validate_reaped(reaped) {
            return Err((stage, reason));
        }
        let Some(status) = reaped.daemon_exit else {
            return Err((
                stage,
                "No exact provider child reap proves writer closure.".into(),
            ));
        };
        self.prepare_close(stage, ClosureEvidence::ProviderReaped { status })
    }

    /// Reconcile an approved attempt whose preparation was never taken before
    /// a fallible approval call returned. No String error proves never-granted;
    /// exact reap plus the ORIGINAL reserved file produces closed Data instead.
    pub(super) fn prepare_reaped_preparation(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
        preparation: &StagePreparation,
        reaped: &ProviderReaped,
    ) -> Result<ClosePreparation, String> {
        self.validate_reaped(reaped)?;
        if reaped.daemon_exit.is_none() {
            return Err("No exact provider child reap proves reservation writer closure.".into());
        }
        let runtime = self.runtime();
        let (mut job, key) = runtime
            .lock_ready_preparation(offer, destination, preparation, true)
            .map_err(|error| error.to_string())?;
        runtime.staged.borrow_mut().insert(key.clone());
        let stage = job
            .stage
            .take()
            .expect("ready original reservation checked");
        match self.prepare_reaped_close(Box::new(stage), reaped) {
            Ok(close) => {
                job.status = PreparationStatus::Taken;
                Ok(close)
            }
            Err((stage, reason)) => {
                job.stage = Some(*stage);
                runtime.staged.borrow_mut().remove(&key);
                Err(reason)
            }
        }
    }

    fn prepare_close(
        &self,
        stage: Box<ReceiveStage>,
        closure: ClosureEvidence,
    ) -> Result<ClosePreparation, (Box<ReceiveStage>, String)> {
        let runtime = self.runtime();
        let key = (
            stage.offer.transfer.clone(),
            stage.offer.authorization_serial,
        );
        if stage.launch != runtime.spec.launch
            || runtime.bound_provider.as_ref() != Some(&stage.offer.transfer.provider)
            || !runtime.staged.borrow().contains(&key)
            || runtime
                .closes
                .borrow()
                .iter()
                .any(|job| job.offer() == &stage.offer)
        {
            return Err((
                stage,
                "This receive stage already has close work or belongs to another launch.".into(),
            ));
        }
        let key = Arc::new(CloseKey {
            guard: Arc::clone(&runtime.route_guard),
            launch: runtime.spec.launch,
            scope: runtime.spec.scope_identity,
            offer: stage.offer.clone(),
            closure,
        });
        let job = ClosePreparation(
            Arc::new(Mutex::new(CloseJob {
                stage: Some(*stage),
                closed: None,
                status: NativeWorkStatus::Pending,
                count: NativeWorkCount::new(&runtime.native_pending),
            })),
            key,
        );
        runtime.closes.borrow_mut().push(job.clone());
        Ok(job)
    }

    /// Actor only, no filesystem operation. Ready work is taken only from
    /// the exact retained job before its original stage key is retired.
    pub(super) fn accept_closed(&self, prepared: &ClosePreparation) -> Result<ClosedStage, String> {
        let runtime = self.runtime();
        if !Arc::ptr_eq(&prepared.1.guard, &runtime.route_guard)
            || prepared.1.launch != runtime.spec.launch
            || prepared.1.scope != runtime.spec.scope_identity
            || runtime.bound_provider.as_ref() != Some(&prepared.offer().transfer.provider)
            || !runtime
                .closes
                .borrow()
                .iter()
                .any(|job| job.same_job(prepared))
        {
            return Err("The close result belongs to another native owner.".into());
        }
        let mut job = prepared
            .0
            .try_lock()
            .map_err(|_| "Receive close work is still running or requires retry.".to_owned())?;
        let key = (
            prepared.offer().transfer.clone(),
            prepared.offer().authorization_serial,
        );
        if job.status != NativeWorkStatus::Ready
            || !runtime.staged.borrow().contains(&key)
            || job.closed.as_ref().is_none_or(|closed| {
                closed.offer() != prepared.offer() || closed.closure != prepared.1.closure
            })
        {
            return Err("No exact ready close result can retire this receive stage.".into());
        }
        let closed = job.closed.take().expect("ready result was checked");
        job.status = NativeWorkStatus::Taken;
        job.count.accepted();
        runtime.staged.borrow_mut().remove(&key);
        Ok(closed)
    }

    /// Actor only. Invalidate the route before moving only native child/log
    /// capabilities into the retained stop job; no wait, fstat or FD clone.
    pub(super) fn prepare_shutdown(&mut self) -> ProviderStop {
        self.runtime_mut().prepare_shutdown()
    }
    pub(super) fn accept_shutdown(
        &mut self,
        stop: &ProviderStop,
    ) -> Result<ProviderReaped, String> {
        self.runtime_mut()
            .accept_shutdown(stop)
            .map_err(|error| error.to_string())
    }

    /// Called after all per-file disposition/adoption and Agent retirement.
    /// Preparing this job performs no storage I/O or descriptor cloning.
    pub(super) fn prepare_finalization(
        &mut self,
        mode: FinalizationMode,
    ) -> Result<ProviderFinalization, String> {
        let runtime = self.runtime_mut();
        if let Some(finalization) = &runtime.finalization {
            let job = finalization
                .0
                .try_lock()
                .map_err(|_| "Storage finalization is already working.".to_owned())?;
            return if job.mode == mode {
                Ok(finalization.clone())
            } else {
                Err("A different storage finalization already owns this scope.".into())
            };
        }
        if runtime.native_pending.load(Ordering::Acquire) != 0
            || runtime.preparation_active.load(Ordering::Acquire) != 0
            || runtime.route_guard.workers.load(Ordering::Acquire) != 0
            || !runtime.staged.borrow().is_empty()
            || !runtime
                .stop
                .as_ref()
                .is_some_and(|stop| stop.status() == NativeWorkStatus::Taken)
            || runtime.preparations.borrow().iter().any(|job| {
                !matches!(
                    job.status(),
                    PreparationStatus::Taken | PreparationStatus::Cleaned
                )
            })
            || !runtime.unadmitted.borrow().stages.is_empty()
            || !runtime.unadmitted.borrow().failures.is_empty()
        {
            return Err("Actual native or per-stage work still needs explicit acceptance before finalization.".into());
        }
        let finalization = ProviderFinalization(
            Arc::new(Mutex::new(FinalizationJob {
                mode,
                result: None,
                status: NativeWorkStatus::Pending,
                count: NativeWorkCount::new(&runtime.native_pending),
            })),
            Arc::clone(&runtime.spec),
        );
        runtime.finalization = Some(finalization.clone());
        Ok(finalization)
    }

    /// Actor-only acceptance of actual storage completion; no filesystem I/O.
    pub(super) fn accept_finalization(
        &mut self,
        finalization: &ProviderFinalization,
    ) -> Result<Option<super::recovery::RecoveryHandoff>, String> {
        let runtime = self.runtime_mut();
        if !Arc::ptr_eq(&runtime.spec, &finalization.1)
            || !runtime
                .finalization
                .as_ref()
                .is_some_and(|owned| Arc::ptr_eq(&owned.0, &finalization.0))
        {
            return Err("The storage finalization belongs to another native owner.".into());
        }
        let mut job = finalization
            .0
            .try_lock()
            .map_err(|_| "Storage finalization is still running or needs retry.".to_owned())?;
        if !matches!(
            job.status,
            NativeWorkStatus::Ready | NativeWorkStatus::Taken
        ) {
            return Err("There is no ready storage finalization receipt.".into());
        }
        let result = job
            .result
            .as_ref()
            .ok_or("Storage finalization has no actual result.")?
            .clone();
        match &result {
            Some(handoff) => runtime.recovery_handoff = Some(handoff.clone()),
            None => runtime.scaffold_removed = true,
        }
        job.status = NativeWorkStatus::Taken;
        job.count.accepted();
        Ok(result)
    }

    /// Reaping establishes closure, never completeness. The caller records a
    /// Retained result for ambiguous data and requires explicit Save/Discard.
    #[cfg(test)]
    pub(super) fn close_stage(&self, stage: &ReceiveStage) -> io::Result<ClosedStage> {
        let runtime = self.runtime();
        if stage.launch != runtime.spec.launch
            || runtime.bound_provider.as_ref() != Some(&stage.offer.transfer.provider)
        {
            return Err(refused(
                "The receive stage belongs to another Bluetooth launch.",
            ));
        }
        let provider_exit = runtime
            .daemon_exit
            .ok_or_else(|| refused("The Bluetooth provider has not been reaped."))?;
        let closed = closed_stage(
            stage,
            ClosureEvidence::ProviderReaped {
                status: provider_exit,
            },
        )?;
        runtime.staged.borrow_mut().remove(&(
            stage.offer.transfer.clone(),
            stage.offer.authorization_serial,
        ));
        Ok(closed)
    }

    /// Worker-only. A failure retains the handle and data for a cleanup retry.
    #[cfg(test)]
    pub(super) fn shutdown(&mut self) -> io::Result<()> {
        self.runtime_mut().shutdown()
    }
}

impl Runtime {
    fn revoke_route(
        &mut self,
        reason: impl Into<String>,
        clear_provider: bool,
        clear_admission: bool,
    ) {
        self.route_guard.active.store(false, Ordering::Release);
        if clear_provider {
            self.provider = None;
        }
        if clear_admission {
            self.admission = None;
        }
        self.profile = ProfileReadiness::Failed {
            reason: reason.into(),
        };
    }

    fn lock_ready_preparation<'a>(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
        preparation: &'a StagePreparation,
        require_registered: bool,
    ) -> io::Result<(std::sync::MutexGuard<'a, PreparationJob>, (TransferId, u32))> {
        let job = preparation
            .0
            .try_lock()
            .map_err(|_| refused("The preparation is still working or needs retained cleanup."))?;
        let registered = !require_registered
            || self
                .preparations
                .borrow()
                .iter()
                .any(|owned| Arc::ptr_eq(&owned.0, &preparation.0));
        if job.status != PreparationStatus::Ready
            || job.launch != self.spec.launch
            || &job.offer != offer
            || &job.destination != destination
            || !Arc::ptr_eq(&job.recovery, &self.spec.recovery)
            || !registered
        {
            return Err(refused(
                "The prepared stage belongs to another offer or launch.",
            ));
        }
        let key = (offer.transfer.clone(), offer.authorization_serial);
        if self.staged.borrow().contains(&key) {
            return Err(refused("This receive attempt already owns a stage."));
        }
        let stage = job
            .stage
            .as_ref()
            .ok_or_else(|| refused("The prepared stage is missing."))?;
        stage
            .ticket
            .as_ref()
            .ok_or_else(|| refused("The prepared stage has no durable custody."))?
            .matches_cached(stage, destination)?;
        Ok((job, key))
    }

    fn finalized(&self) -> bool {
        (self.scaffold_removed || self.recovery_handoff.is_some())
            && self.bus.is_none()
            && self.daemon.is_none()
            && self.bus_stdout.is_none()
            && self.profile_reader.is_none()
            && self.admission.is_none()
            && self.native_pending.load(Ordering::Acquire) == 0
            && self.preparation_active.load(Ordering::Acquire) == 0
            && self.route_guard.workers.load(Ordering::Acquire) == 0
            && self.staged.borrow().is_empty()
    }

    fn settle(&mut self) -> io::Result<()> {
        if self.native_pending.load(Ordering::Acquire) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Native close work still awaits actor acceptance.",
            ));
        }
        self.shutdown()?;
        if self.route_guard.workers.load(Ordering::Acquire) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "An owned route worker is still finishing.",
            ));
        }
        if self.native_pending.load(Ordering::Acquire) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Native close work still awaits actor acceptance.",
            ));
        }
        if self.recovery_handoff.is_some() {
            return Ok(());
        }
        for preparation in self.preparations.borrow().iter() {
            if preparation.status() == PreparationStatus::Working {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Receive preparation is still working.",
                ));
            }
            preparation.cleanup_unadmitted()?;
        }
        let mut retained = self.unadmitted.borrow_mut();
        retained.cleanup()?;
        // Held-object retirement survives partial retries; absence of an old
        // pathname never substitutes for a matching positive receipt.
        self.spec.remove_empty()?;
        self.scaffold_removed = true;
        Ok(())
    }

    fn prepare_shutdown(&mut self) -> ProviderStop {
        self.route_guard.active.store(false, Ordering::Release);
        self.admission = None;
        if let Some(stop) = &self.stop {
            return stop.clone();
        }
        let stop = ProviderStop(Arc::new(Mutex::new(StopJob {
            daemon: self.daemon.take(),
            bus: self.bus.take(),
            profile_reader: self.profile_reader.take(),
            bus_stdout: self.bus_stdout.take(),
            daemon_exit: self.daemon_exit,
            bus_exit: self.bus_exit,
            status: NativeWorkStatus::Pending,
            count: NativeWorkCount::new(&self.native_pending),
        })));
        self.stop = Some(stop.clone());
        stop
    }

    fn accept_shutdown(&mut self, stop: &ProviderStop) -> io::Result<ProviderReaped> {
        if !self
            .stop
            .as_ref()
            .is_some_and(|owned| Arc::ptr_eq(&owned.0, &stop.0))
        {
            return Err(refused(
                "The stop result belongs to another owned provider.",
            ));
        }
        let mut job = stop
            .0
            .try_lock()
            .map_err(|_| refused("The native stop worker is still running or needs retry."))?;
        if !matches!(
            job.status,
            NativeWorkStatus::Ready | NativeWorkStatus::Taken
        ) || job.daemon.is_some()
            || job.bus.is_some()
            || job.profile_reader.is_some()
            || job.bus_stdout.is_some()
        {
            return Err(refused(
                "The exact native child resources have not been reaped.",
            ));
        }
        self.daemon_exit = job.daemon_exit;
        self.bus_exit = job.bus_exit;
        job.status = NativeWorkStatus::Taken;
        job.count.accepted();
        Ok(ProviderReaped {
            guard: Arc::clone(&self.route_guard),
            launch: self.spec.launch,
            scope: self.spec.scope_identity,
            provider: self.bound_provider.clone(),
            daemon_exit: self.daemon_exit,
        })
    }

    fn shutdown(&mut self) -> io::Result<()> {
        if self
            .stop
            .as_ref()
            .is_some_and(|stop| stop.status() != NativeWorkStatus::Taken)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Retained stop work still awaits actor acceptance.",
            ));
        }
        let stop = self.prepare_shutdown();
        stop.run().map_err(|reason| refused(&reason))?;
        self.accept_shutdown(&stop)?;
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if self.finalized() {
            return;
        }
        if let Err(error) = self.settle() {
            eprintln!("Bluetooth provider cleanup is unfinished; storage is retained: {error}");
        }
    }
}

impl Drop for OwnedProvider {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.route_guard.active.store(false, Ordering::Release);
            if runtime.finalized() {
                // Finalized runtime skips Drop storage cleanup; drop synchronously instead of
                // spawning retire().
                drop(runtime);
            } else {
                owned_work::retire(runtime);
            }
        }
    }
}

/// Deterministic filesystem fixture only. This never executes a native child;
/// the cached reap is explicitly controlled test evidence.
#[cfg(test)]
pub(super) fn controlled_closed_stage(
    parent: &Path,
    launch: RequestId,
    offer: &IncomingOffer,
    destination: &Destination,
    bytes: &[u8],
) -> io::Result<(OwnedProvider, ClosedStage, ControlledRoot)> {
    use std::os::unix::process::ExitStatusExt;
    let spec = LaunchSpec::prepare(parent, launch)?;
    let root = ControlledRoot(spec.root.file.try_clone()?);
    let mut provider = OwnedProvider::new(spec);
    provider.observe_owner(offer.transfer.provider.clone())?;
    let stage = provider.stage(offer, destination)?;
    let mut writer: File = openat(
        &stage.directory,
        PAYLOAD,
        OFlags::WRONLY | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into();
    writer.write_all(bytes)?;
    drop(writer);
    provider.runtime_mut().daemon_exit = Some(ExitStatus::from_raw(0));
    let closed = provider.close_stage(&stage)?;
    drop(stage);
    Ok((provider, closed, root))
}

#[cfg(test)]
pub(super) struct ControlledRoot(File);
#[cfg(test)]
impl Drop for ControlledRoot {
    fn drop(&mut self) {
        owned_work::finish_retirements_for_test();
        let _ = fchmod(&self.0, Mode::from_raw_mode(0o700));
    }
}

#[cfg(test)]
fn closed_stage(stage: &ReceiveStage, closure: ClosureEvidence) -> io::Result<ClosedStage> {
    let bytes = stage.held_metadata()?.len();
    Ok(closed_owned(stage.try_clone()?, bytes, closure))
}

fn closed_owned(stage: ReceiveStage, bytes: u64, closure: ClosureEvidence) -> ClosedStage {
    ClosedStage {
        stage, bytes,
        completeness: CompletionUnconfirmed {
            reason: "The stock Bluetooth provider does not distinguish successful finalization from abort or disconnect at the advertised length.".into(),
        },
        closure, payload_present: true, directory_present: true, publication: None, retention: None, retention_failure: None, disposition_durable: false,
    }
}

fn unprivileged_account(status: &str) -> io::Result<u32> {
    let values = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .ok_or_else(|| refused("The Bluetooth helper account cannot be checked."))?;
    let ids: Vec<u32> = values
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| refused("The Bluetooth helper account cannot be checked."))?;
    let no_capabilities = ["CapEff:", "CapPrm:", "CapInh:", "CapAmb:"]
        .iter()
        .all(|prefix| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(*prefix))
                .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
                == Some(0)
        });
    match ids.as_slice() {
        [real, effective, saved, filesystem]
            if *real != 0
                && real == effective
                && real == saved
                && real == filesystem
                && no_capabilities =>
        {
            Ok(*real)
        }
        _ => Err(refused(
            "The Bluetooth helper must run as the account without capabilities.",
        )),
    }
}

fn absolute_directory(path: &Path) -> io::Result<File> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return Err(refused(
            "Bluetooth storage needs an ordinary absolute directory.",
        ));
    }
    Ok(openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?
    .into())
}

fn directory_at(parent: &File, name: &OsStr) -> io::Result<File> {
    Ok(openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?
    .into())
}

fn private_directory(file: &File, uid: u32, mode: u32) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o7777 != mode {
        return Err(refused(
            "Bluetooth storage has unexpected ownership or permissions.",
        ));
    }
    Ok(())
}

fn write_bus_config(config: &mut File, uid: u32, address: &str) -> io::Result<()> {
    // dbus-daemon validates config <listen> before applying --address, so declare the socket here.
    write!(config, "<busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth><policy context=\"default\"><allow user=\"{uid}\"/><allow own=\"*\"/><allow send_destination=\"*\"/><allow receive_sender=\"*\"/></policy></busconfig>")
}

fn bus_address(path: &Path) -> String {
    use std::fmt::Write;
    let mut result = "unix:path=".to_owned();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/_-.".contains(byte) {
            result.push(char::from(*byte));
        } else {
            write!(result, "%{byte:02x}").expect("writing an address into a string");
        }
    }
    result
}

fn refused(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

#[cfg(test)]
#[path = "owned_provider_tests.rs"]
mod tests;
