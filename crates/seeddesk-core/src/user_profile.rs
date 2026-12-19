//! The signed-in account's profile, through AccountsService only.
//!
//! `Client` is a slow worker API. `Observer` owns a worker and publishes the
//! newest snapshot, with no timer, persistent cache, or writes on reads.

use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    PROPERTIES_INTERFACE,
};
use seeddesk_ui_contract::background::Image;
use seeddesk_wait::{Flag, Wake};
use std::{
    collections::BTreeMap,
    fmt,
    fs::OpenOptions,
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::TryRecvError,
        Arc, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordIoError {
    Unavailable,
    Lost,
    Cancelled,
}
pub enum PasswordEvent {
    Output(crate::authentication::PrivateBytes),
    ResponseReady,
    Exit(bool),
    Cancelled,
}
/// The fixed installed passwd program, with the invoking user's unchanged
/// credentials, on a private PTY. It supplies transport only, no PAM policy.
pub struct PasswordProcess {
    master: std::os::fd::OwnedFd,
    child: std::process::Child,
    process: seeddesk_wait::Process,
    ended: bool,
}
impl PasswordProcess {
    pub fn start(uid: u32) -> Result<Self, PasswordIoError> {
        use std::{
            os::{fd::FromRawFd, unix::process::CommandExt},
            process::{Command, Stdio},
        };
        // SAFETY: identity getters cannot fail and read only this process.
        if uid != current_uid() || unsafe { libc::geteuid() } != uid || uid == 0 {
            return Err(PasswordIoError::Unavailable);
        }
        crate::system_executables::resolved_system_executable(
            "/usr/bin/passwd",
            "the installed account password program",
        )
        .map_err(|_| PasswordIoError::Unavailable)?;
        crate::authentication::protect_process_credentials()
            .map_err(|_| PasswordIoError::Unavailable)?;
        // SAFETY: creates a new close-on-exec terminal descriptor, owned below.
        let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(PasswordIoError::Unavailable);
        }
        // SAFETY: successful open returned an exclusively owned descriptor.
        let master = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let mut name = [0_i8; 256];
        // SAFETY: live terminal descriptor and bounded writable name buffer.
        if unsafe { libc::grantpt(fd) } != 0
            || unsafe { libc::unlockpt(fd) } != 0
            || unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } != 0
        {
            return Err(PasswordIoError::Unavailable);
        }
        // SAFETY: ptsname_r succeeded and wrote a NUL-terminated path.
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_str()
            .map_err(|_| PasswordIoError::Unavailable)?;
        let slave = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| PasswordIoError::Unavailable)?;
        mask_terminal(slave.as_raw_fd()).map_err(|_| PasswordIoError::Unavailable)?;
        let duplicate = || {
            slave
                .try_clone()
                .map(Stdio::from)
                .map_err(|_| PasswordIoError::Unavailable)
        };
        let mut command = Command::new("/usr/bin/passwd");
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TERM", "dumb")
            .current_dir("/")
            .stdin(duplicate()?)
            .stdout(duplicate()?)
            .stderr(duplicate()?);
        // No username or options: passwd selects its own invoking account.
        // SAFETY: only async-signal-safe syscalls after fork, no allocation/locks.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|_| PasswordIoError::Unavailable)?;
        let process = match seeddesk_wait::Process::of_child(&child) {
            Ok(process) => process,
            Err(_) => {
                // SAFETY: the successful pre_exec made this owned child the
                // leader of its private process group; it is not reaped yet.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(PasswordIoError::Unavailable);
            }
        };
        // SAFETY: fcntl changes only the owned master descriptor's file flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_RDWR | libc::O_NONBLOCK) } < 0 {
            // SAFETY: same private, still-unreaped process group as above.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(PasswordIoError::Unavailable);
        }
        Ok(Self {
            master,
            child,
            process,
            ended: false,
        })
    }
    /// Multiplex native output, actual child exit, response availability and
    /// cancellation. It waits for events, never a timer or a prompt string.
    pub fn next(
        &mut self,
        responses: &impl AsFd,
        cancel: &Flag,
    ) -> Result<PasswordEvent, PasswordIoError> {
        use seeddesk_wait::{first_ready, Forever, Interest};
        loop {
            if cancel.is_raised() {
                return Ok(PasswordEvent::Cancelled);
            }
            let mut bytes = crate::authentication::PrivateBytes(vec![0; 4096]);
            // SAFETY: read writes at most this allocation's initialized length.
            let read = unsafe {
                libc::read(
                    self.master.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                )
            };
            if read > 0 {
                bytes.truncate(read as usize);
                return Ok(PasswordEvent::Output(bytes));
            }
            let error = std::io::Error::last_os_error();
            let eof = read == 0 || (read < 0 && error.raw_os_error() == Some(libc::EIO));
            if read < 0
                && !eof
                && !matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                )
            {
                return Err(PasswordIoError::Lost);
            }
            if self.process.ended().map_err(|_| PasswordIoError::Lost)? {
                self.kill_group(); // zombie leader's PID cannot have been reused.
                let status = self.child.wait().map_err(|_| PasswordIoError::Lost)?;
                self.ended = true;
                return Ok(PasswordEvent::Exit(status.success()));
            }
            if eof {
                let _ = first_ready(
                    &[
                        (cancel.as_fd(), Interest::Readable),
                        (self.process.as_fd(), Interest::Readable),
                    ],
                    &Forever,
                )
                .map_err(|_| PasswordIoError::Lost)?;
            } else {
                let ready = first_ready(
                    &[
                        (cancel.as_fd(), Interest::Readable),
                        (self.master.as_fd(), Interest::Readable),
                        (self.process.as_fd(), Interest::Readable),
                        (responses.as_fd(), Interest::Readable),
                    ],
                    &Forever,
                )
                .map_err(|_| PasswordIoError::Lost)?;
                if ready == Some(3) {
                    return Ok(PasswordEvent::ResponseReady);
                }
            }
        }
    }
    pub fn write_response(&mut self, secret: &[u8], cancel: &Flag) -> Result<(), PasswordIoError> {
        use seeddesk_wait::{first_ready, Forever, Interest};
        if self.ended || secret.len() > 510 || secret.iter().any(u8::is_ascii_control) {
            return Err(PasswordIoError::Lost);
        }
        mask_terminal(self.master.as_raw_fd()).map_err(|_| PasswordIoError::Lost)?;
        let mut bytes = crate::authentication::PrivateBytes(Vec::with_capacity(secret.len() + 1));
        bytes.extend_from_slice(secret);
        bytes.push(b'\n');
        let mut offset = 0;
        while offset < bytes.len() {
            if cancel.is_raised() {
                return Err(PasswordIoError::Cancelled);
            }
            // SAFETY: the live descriptor reads the supplied initialized slice.
            let wrote = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    bytes[offset..].as_ptr().cast(),
                    bytes.len() - offset,
                )
            };
            if wrote > 0 {
                offset += wrote as usize;
                continue;
            }
            if wrote == 0 {
                return Err(PasswordIoError::Lost);
            }
            match std::io::Error::last_os_error().kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => {
                    let _ = first_ready(
                        &[
                            (cancel.as_fd(), Interest::Readable),
                            (self.master.as_fd(), Interest::Writable),
                        ],
                        &Forever,
                    )
                    .map_err(|_| PasswordIoError::Lost)?;
                }
                _ => return Err(PasswordIoError::Lost),
            }
        }
        Ok(()) // PrivateBytes wipes the serialized response on all paths.
    }
    fn kill_group(&self) {
        // SAFETY: setsid made this unreaped child's PID its private group ID.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
    }
    pub fn cancel(&mut self) {
        if !self.ended {
            self.kill_group();
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.ended = true;
        }
    }
}
impl Drop for PasswordProcess {
    fn drop(&mut self) {
        self.cancel();
    }
}
fn mask_terminal(fd: i32) -> std::io::Result<()> {
    let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr initializes this object on success from the live PTY.
    if unsafe { libc::tcgetattr(fd, attributes.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: successful tcgetattr initialized the complete termios object.
    let mut attributes = unsafe { attributes.assume_init() };
    attributes.c_lflag &= !(libc::ECHO | libc::ECHONL);
    // SAFETY: tcsetattr reads a fully initialized termios object.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &attributes) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub const SERVICE: &str = "org.freedesktop.Accounts";
pub const PATH: &str = "/org/freedesktop/Accounts";
pub const USER_INTERFACE: &str = "org.freedesktop.Accounts.User";
pub const THUMBNAIL_EDGE: u32 = 128;
const CALL: crate::clock::Watchdog = crate::clock::Watchdog::named("user_profile.call");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub uid: u32,
    pub username: String,
    pub real_name: String,
    pub icon_file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Denied,
    Cancelled,
    /// The caller must refresh before deciding whether a write took effect.
    Uncertain,
    Invalid(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "The account service is unavailable. Refresh to try again.",
            Self::Denied => "The host did not authorize this account change.",
            Self::Cancelled => "The account change was cancelled.",
            Self::Uncertain => {
                "The account service did not confirm the result. Refresh to check your account."
            }
            Self::Invalid(message) => message,
        })
    }
}
impl std::error::Error for Error {}

/// Kernel identity, never USER, LOGNAME, or an account selected by the UI.
pub fn current_uid() -> u32 {
    // SAFETY: getuid takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// Must outlive the D-Bus call and readback; uses shared NSS home so AccountsService can read it
/// (not private /tmp).
pub struct SubmittedIcon {
    file: tempfile::NamedTempFile,
}
impl SubmittedIcon {
    pub fn create(png: &[u8]) -> Result<Self, Error> {
        if png.len() > 1024 * 1024 || crate::icon::decode_png(png).is_err() {
            return Err(Error::Invalid(
                "The converted account picture could not be submitted.".into(),
            ));
        }
        let account = crate::authentication::identity::by_uid(current_uid())
            .map_err(|_| Error::Unavailable)?;
        Self::create_in(png, &account.home)
    }
    fn create_in(png: &[u8], directory: &Path) -> Result<Self, Error> {
        let mut file = tempfile::Builder::new()
            .prefix(".seeddesk-account-")
            .suffix(".png")
            .tempfile_in(directory)
            .map_err(|_| {
                Error::Invalid(
                    "Your account picture could not be prepared in your home folder.".into(),
                )
            })?;
        file.write_all(png)
            .and_then(|()| file.flush())
            .map_err(|_| Error::Invalid("Your account picture could not be prepared.".into()))?;
        Ok(Self { file })
    }
    pub fn path(&self) -> &Path {
        self.file.path()
    }
    /// Worker-only byte readback. AccountsService's copy must match the
    /// submitted PNG before the Settings draft is marked saved.
    pub fn confirm(&self, profile: &Profile) -> Result<(), Error> {
        let original = read_icon_bytes(self.path()).map_err(|_| Error::Uncertain)?;
        let copied =
            read_icon_bytes(Path::new(&profile.icon_file)).map_err(|_| Error::Uncertain)?;
        if original != copied {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub profile: Profile,
    /// At most 128 * 128 straight RGBA pixels, retained only in memory.
    pub thumbnail: Option<Arc<Image>>,
    /// A missing/unreadable photo does not erase the account's identity.
    pub picture_error: Option<String>,
}

pub fn valid_real_name(name: &str) -> bool {
    name.len() <= 1024 && !name.chars().any(char::is_control) && !name.contains([':', ','])
}

fn invalid_reply() -> Error {
    Error::Invalid("The account service returned an invalid account. Refresh to try again.".into())
}

/// Small injectable boundary: tests supply messages, never reach host accounts.
pub trait Transport: Send {
    fn call(&mut self, message: Message) -> Result<Message, Error>;
}

pub struct Client<T = SystemBus> {
    uid: u32,
    transport: T,
}
impl Client<SystemBus> {
    /// Call from a worker; the bus handshake and NSS services can take time.
    pub fn system() -> Result<Self, Error> {
        Self::system_with_cancel(Arc::new(Flag::new().map_err(|_| Error::Unavailable)?))
    }
    pub fn system_with_cancel(cancel: Arc<Flag>) -> Result<Self, Error> {
        let uid = current_uid();
        let transport = SystemBus::connect(uid, cancel)?;
        Ok(Self { uid, transport })
    }
}
impl<T: Transport> Client<T> {
    pub fn from_transport(uid: u32, transport: T) -> Self {
        Self { uid, transport }
    }
    pub fn uid(&self) -> u32 {
        self.uid
    }

    fn find(&mut self) -> Result<String, Error> {
        let reply = self.transport.call(
            Message::call(SERVICE, PATH, SERVICE, "FindUserById")
                .with_body(vec![Value::Int64(i64::from(self.uid))]),
        )?;
        let [Value::ObjectPath(path)] = reply.body.as_slice() else {
            return Err(invalid_reply());
        };
        if path != &format!("{PATH}/User{}", self.uid) {
            return Err(invalid_reply());
        }
        Ok(path.clone())
    }
    fn read_path(&mut self, path: &str) -> Result<Profile, Error> {
        let reply = self.transport.call(
            Message::call(SERVICE, path, PROPERTIES_INTERFACE, "GetAll")
                .with_body(vec![Value::Str(USER_INTERFACE.into())]),
        )?;
        parse_profile(self.uid, &reply.body)
    }
    pub fn read(&mut self) -> Result<Profile, Error> {
        let path = self.find()?;
        self.read_path(&path)
    }
    pub fn set_real_name(&mut self, name: &str) -> Result<Profile, Error> {
        if !valid_real_name(name) {
            return Err(Error::Invalid(
                "Use a full name without control characters, colons or commas.".into(),
            ));
        }
        let path = self.find()?;
        // Validate the actual account, not just the path, before any mutation.
        self.read_path(&path)?;
        self.transport.call(
            Message::call(SERVICE, &path, USER_INTERFACE, "SetRealName")
                .with_body(vec![Value::Str(name.into())]),
        )?;
        let actual = self.read().map_err(|_| Error::Uncertain)?;
        if actual.real_name != name {
            return Err(Error::Uncertain);
        }
        Ok(actual)
    }
    /// Empty resets to the service's default. The supplied regular image must
    /// remain caller-readable until this call has returned.
    pub fn set_icon_file(&mut self, file: &str) -> Result<Profile, Error> {
        if !valid_icon_path(file) {
            return Err(Error::Invalid(
                "Choose an image with an absolute file path.".into(),
            ));
        }
        let path = self.find()?;
        self.read_path(&path)?;
        self.transport.call(
            Message::call(SERVICE, &path, USER_INTERFACE, "SetIconFile")
                .with_body(vec![Value::Str(file.into())]),
        )?;
        // AccountsService copies icons to its own path (and returns ~/.face on reset even if
        // absent), so don't compare against input.
        let actual = self.read().map_err(|_| Error::Uncertain)?;
        if !file.is_empty() && actual.icon_file.is_empty() {
            return Err(Error::Uncertain);
        }
        Ok(actual)
    }
}

fn valid_icon_path(path: &str) -> bool {
    path.len() <= 4096
        && (path.is_empty() || Path::new(path).is_absolute())
        && !path.chars().any(char::is_control)
}

fn parse_profile(uid: u32, body: &[Value]) -> Result<Profile, Error> {
    let [Value::Array { element, items }] = body else {
        return Err(invalid_reply());
    };
    if element != "{sv}" || items.len() > 128 {
        return Err(invalid_reply());
    }
    let mut properties = BTreeMap::new();
    for entry in items {
        let Value::DictEntry(key, value) = entry else {
            return Err(invalid_reply());
        };
        let (Value::Str(key), Value::Variant(value)) = (key.as_ref(), value.as_ref()) else {
            return Err(invalid_reply());
        };
        if properties.insert(key.as_str(), value.as_ref()).is_some() {
            return Err(invalid_reply());
        }
    }
    if properties.get("Uid") != Some(&&Value::Uint64(u64::from(uid))) {
        return Err(invalid_reply());
    }
    let text = |key| match properties.get(key) {
        Some(Value::Str(value)) => Ok(value.clone()),
        _ => Err(invalid_reply()),
    };
    let profile = Profile {
        uid,
        username: text("UserName")?,
        real_name: text("RealName")?,
        icon_file: text("IconFile")?,
    };
    if !crate::authentication::identity::supported_name(&profile.username)
        || !valid_real_name(&profile.real_name)
        || !valid_icon_path(&profile.icon_file)
    {
        return Err(invalid_reply());
    }
    Ok(profile)
}

fn remote_error(name: Option<&str>) -> Error {
    match name {
        Some(
            "org.freedesktop.Accounts.Error.PermissionDenied"
            | "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.DBus.Error.AuthFailed"
            | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
        ) => Error::Denied,
        Some(
            "org.freedesktop.PolicyKit1.Error.Cancelled"
            | "org.freedesktop.Accounts.Error.Cancelled",
        ) => Error::Cancelled,
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.Accounts.Error.UserDoesNotExist",
        ) => Error::Unavailable,
        _ => Error::Uncertain,
    }
}

pub struct SystemBus {
    connection: Connection,
    cancel: Arc<Flag>,
    uid: u32,
    owner: Option<String>,
    dirty: bool,
}
impl SystemBus {
    fn connect(uid: u32, cancel: Arc<Flag>) -> Result<Self, Error> {
        if cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        let connection = Connection::open(Path::new("/run/dbus/system_bus_socket"), uid)
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            connection,
            cancel,
            uid,
            owner: None,
            dirty: false,
        })
    }
    fn subscribe(&mut self) -> Result<(), Error> {
        for rule in [
            format!("type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{SERVICE}'"),
            format!("type='signal',sender='{SERVICE}',interface='{USER_INTERFACE}',member='Changed',path='{PATH}/User{}'", self.uid),
            format!("type='signal',sender='{SERVICE}',interface='{PROPERTIES_INTERFACE}',member='PropertiesChanged',path='{PATH}/User{}'", self.uid),
            format!("type='signal',sender='{SERVICE}',interface='{SERVICE}',member='UserAdded'"),
            format!("type='signal',sender='{SERVICE}',interface='{SERVICE}',member='UserDeleted'"),
        ] {
            self.call(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![Value::Str(rule)]))?;
        }
        let reply = self.call(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(SERVICE.into())]),
        );
        if let Ok(reply) = reply {
            if let [Value::Str(owner)] = reply.body.as_slice() {
                self.owner = Some(owner.clone());
            }
        }
        Ok(())
    }
    fn signal(&mut self, message: &Message) {
        if message.kind != MessageKind::Signal {
            return;
        }
        if message.sender.as_deref() == Some(BUS_SERVICE)
            && message.is(BUS_INTERFACE, "NameOwnerChanged")
        {
            if let [Value::Str(service), Value::Str(_old), Value::Str(owner)] =
                message.body.as_slice()
            {
                if service == SERVICE {
                    self.owner = (!owner.is_empty()).then(|| owner.clone());
                    self.dirty = true;
                }
            }
            return;
        }
        if message.sender.as_deref() != self.owner.as_deref() || self.owner.is_none() {
            return;
        }
        if message.path.as_deref() == Some(&format!("{PATH}/User{}", self.uid))
            && (message.is(USER_INTERFACE, "Changed")
                || message.is(PROPERTIES_INTERFACE, "PropertiesChanged"))
        {
            self.dirty = true;
        }
        if message.path.as_deref() == Some(PATH)
            && (message.is(SERVICE, "UserAdded") || message.is(SERVICE, "UserDeleted"))
            && message.body == [Value::ObjectPath(format!("{PATH}/User{}", self.uid))]
        {
            self.dirty = true;
        }
    }
    fn wait(&self, refresh: Option<&Wake>, timeout: Option<Duration>) -> Result<(), Error> {
        let mut watched = vec![
            libc::pollfd {
                fd: self.cancel.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.connection.fd(),
                events: libc::POLLIN
                    | if self.connection.wants_write() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
        ];
        if let Some(refresh) = refresh {
            watched.push(libc::pollfd {
                fd: refresh.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let timeout = timeout.map_or(-1, |t| {
            i32::try_from(t.as_millis()).unwrap_or(i32::MAX).max(1)
        });
        // SAFETY: poll reads/writes initialized descriptors owned for this call.
        let result = unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as _, timeout) };
        if self.cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}
impl Transport for SystemBus {
    fn call(&mut self, mut message: Message) -> Result<Message, Error> {
        if self.cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        // Ask the host's ordinary policy agent; do not install grant rules.
        message.flags |= 0x4; // ALLOW_INTERACTIVE_AUTHORIZATION
        let write = message
            .member
            .as_deref()
            .is_some_and(|m| m.starts_with("Set"));
        let deadline = CALL.deadline(Duration::from_secs(if write { 120 } else { 10 }));
        let serial = self
            .connection
            .send(message)
            .map_err(|_| Error::Unavailable)?;
        loop {
            if self.cancel.is_raised() {
                self.connection.close();
                return Err(Error::Cancelled);
            }
            self.connection.flush().map_err(|_| Error::Uncertain)?;
            let mut result = None;
            for reply in self.connection.receive().map_err(|_| Error::Uncertain)? {
                self.signal(&reply);
                if reply.reply_serial == Some(serial) {
                    result = Some(if reply.kind == MessageKind::Error {
                        Err(remote_error(reply.error_name.as_deref()))
                    } else if reply.kind == MessageKind::MethodReturn {
                        Ok(reply)
                    } else {
                        Err(invalid_reply())
                    });
                }
            }
            if let Some(result) = result {
                return result;
            }
            let remaining = CALL.remaining(deadline);
            if remaining.is_zero() {
                self.connection.close();
                return Err(Error::Uncertain);
            }
            if !self.connection.has_buffered_message() {
                self.wait(None, Some(remaining))?;
            }
        }
    }
}

/// Worker-only file I/O and PNG decode. The retained result has a fixed budget.
pub fn snapshot(profile: Profile) -> Snapshot {
    let image = if profile.icon_file.is_empty() {
        Ok(None)
    } else {
        load_thumbnail(Path::new(&profile.icon_file)).map(|p| Some(Arc::new(p)))
    };
    match image {
        Ok(thumbnail) => Snapshot {
            profile,
            thumbnail,
            picture_error: None,
        },
        Err(message) => Snapshot {
            profile,
            thumbnail: None,
            picture_error: Some(message),
        },
    }
}
fn load_thumbnail(path: &Path) -> Result<Image, String> {
    let bytes = read_icon_bytes(path)?;
    let fail = || "Your profile picture could not be read. Choose another picture.".to_owned();
    let picture = crate::icon::decode_png_with_max_pixels(&bytes, 4 * 1024 * 1024)
        .map_err(|_| fail())?
        .fitted(THUMBNAIL_EDGE);
    Ok(Image {
        width: picture.width,
        height: picture.height,
        pixels: picture.pixels.into_iter().flatten().collect(),
    })
}
fn read_icon_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let fail = || "Your profile picture could not be read. Choose another picture.".to_owned();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| fail())?;
    if !file.metadata().map_err(|_| fail())?.is_file() {
        return Err(fail());
    }
    const BYTES: u64 = 8 * 1024 * 1024;
    let mut bytes = Vec::new();
    file.take(BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| fail())?;
    if bytes.len() as u64 > BYTES {
        return Err(fail());
    }
    Ok(bytes)
}

struct Mailbox {
    epoch: u64,
    value: Option<Result<Snapshot, Error>>,
    ended: bool,
}
impl Mailbox {
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.value = None;
    }
    fn publish(&mut self, epoch: u64, value: Result<Snapshot, Error>) -> bool {
        if epoch != self.epoch {
            return false;
        }
        self.value = Some(value);
        true
    }
}
const MAX_WORKERS: usize = 16;
static LIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);
static CLEANUP: OnceLock<Mutex<Option<seeddesk_wait::Sender<seeddesk_wait::Thread<()>>>>> =
    OnceLock::new();

/// Bounded account workers, including Settings writes and password dialogs.
/// Closing a view signals cancellation immediately. A background janitor owns
/// the unfinished join; all admitted workers together retain at most 16 tasks.
pub struct BackgroundTask {
    cancel: Arc<Flag>,
    worker: Option<seeddesk_wait::Thread<()>>,
    cleanup: seeddesk_wait::Sender<seeddesk_wait::Thread<()>>,
}
impl BackgroundTask {
    pub fn spawn(name: &str, work: impl FnOnce(Arc<Flag>) + Send + 'static) -> Result<Self, Error> {
        let cleanup = CLEANUP.get_or_init(|| Mutex::new(None));
        let mut cleanup = cleanup.lock().unwrap_or_else(|e| e.into_inner());
        if cleanup.is_none() {
            let (send, receive) =
                seeddesk_wait::sync_channel::<seeddesk_wait::Thread<()>>(MAX_WORKERS)
                    .map_err(|_| Error::Unavailable)?;
            thread::Builder::new()
                .name("account-cleanup".into())
                .spawn(move || {
                    use seeddesk_wait::{first_ready, Forever, Interest};
                    let mut workers = Vec::with_capacity(MAX_WORKERS);
                    loop {
                        while let Ok(worker) = receive.try_recv() {
                            workers.push(worker);
                        }
                        let mut index = 0;
                        while index < workers.len() {
                            if workers[index].is_finished() {
                                let _ = workers.swap_remove(index).join();
                                LIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
                            } else {
                                index += 1;
                            }
                        }
                        let mut descriptors = vec![(receive.as_fd(), Interest::Readable)];
                        descriptors.extend(workers.iter().map(|w| (w.as_fd(), Interest::Readable)));
                        let _ = first_ready(&descriptors, &Forever);
                    }
                })
                .map_err(|_| Error::Unavailable)?;
            *cleanup = Some(send);
        }
        let cleanup = cleanup.as_ref().unwrap().clone();
        LIVE_WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                (live < MAX_WORKERS).then_some(live + 1)
            })
            .map_err(|_| Error::Unavailable)?;
        let cancel = match Flag::new() {
            Ok(flag) => Arc::new(flag),
            Err(_) => {
                LIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
                return Err(Error::Unavailable);
            }
        };
        let stopped = cancel.clone();
        match seeddesk_wait::spawn(thread::Builder::new().name(name.into()), move || {
            work(stopped)
        }) {
            Ok(worker) => Ok(Self {
                cancel,
                worker: Some(worker),
                cleanup,
            }),
            Err(_) => {
                LIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
                Err(Error::Unavailable)
            }
        }
    }
    pub fn cancel(&self) {
        self.cancel.raise();
    }
    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(seeddesk_wait::Thread::is_finished)
    }
}
impl Drop for BackgroundTask {
    fn drop(&mut self) {
        self.cancel.raise();
        if let Some(worker) = self.worker.take() {
            if worker.is_finished() {
                let _ = worker.join();
                LIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
            } else {
                // Janitor frees LIVE_WORKERS admission only after joining, so sending here must not
                // wait on capacity.
                let _ = self.cleanup.send(worker);
            }
        }
    }
}
/// One worker and one coalesced snapshot. Drop cancels outstanding bus calls
/// and retires the worker to background cleanup without blocking the GUI.
pub struct Observer {
    uid: u32,
    refresh: Arc<Wake>,
    requested: Arc<AtomicBool>,
    mailbox: Arc<Mutex<Mailbox>>,
    worker: BackgroundTask,
}
impl Observer {
    pub fn start() -> Result<Self, Error> {
        Self::start_with_notify(|| {})
    }
    /// `notify` schedules a UI event; it must not draw or block this worker.
    pub fn start_with_notify(notify: impl Fn() + Send + 'static) -> Result<Self, Error> {
        let uid = current_uid();
        let refresh = Arc::new(Wake::new().map_err(|_| Error::Unavailable)?);
        let requested = Arc::new(AtomicBool::new(true));
        let mailbox = Arc::new(Mutex::new(Mailbox {
            epoch: 0,
            value: None,
            ended: false,
        }));
        let (wake, request, output) = (refresh.clone(), requested.clone(), mailbox.clone());
        let worker = BackgroundTask::spawn("account-profile", move |stop| {
            observe(uid, &stop, &wake, &request, &output, notify);
            output.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
        })?;
        Ok(Self {
            uid,
            refresh,
            requested,
            mailbox,
            worker,
        })
    }
    pub fn uid(&self) -> u32 {
        self.uid
    }
    pub fn try_recv(&self) -> Result<Result<Snapshot, Error>, TryRecvError> {
        let mut mailbox = self.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = mailbox.value.take() {
            Ok(value)
        } else if mailbox.ended {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }
    pub fn refresh(&self) -> Result<(), Error> {
        if self.worker.cancel.is_raised() {
            return Err(Error::Cancelled);
        }
        // Publication and refresh share this lock: an old read can neither
        // replace the new epoch's value nor leave a queued snapshot behind.
        let mut mailbox = self.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        mailbox.invalidate();
        self.requested.store(true, Ordering::Release);
        drop(mailbox);
        self.refresh.wake().map_err(|_| Error::Unavailable)
    }
}
fn observe(
    uid: u32,
    stop: &Arc<Flag>,
    wake: &Wake,
    request: &AtomicBool,
    mailbox: &Mutex<Mailbox>,
    notify: impl Fn(),
) {
    let epoch = || mailbox.lock().unwrap_or_else(|e| e.into_inner()).epoch;
    let publish = |epoch, value| {
        let accepted = mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .publish(epoch, value);
        if accepted {
            notify();
        }
    };
    let mut client: Option<Client<SystemBus>> = None;
    while !stop.is_raised() {
        let _ = wake.clear();
        let requested = request.swap(false, Ordering::AcqRel);
        if client.is_none() && requested {
            let began = epoch();
            match SystemBus::connect(uid, stop.clone()).and_then(|mut bus| {
                bus.subscribe()?;
                Ok(Client::from_transport(uid, bus))
            }) {
                Ok(connected) => client = Some(connected),
                Err(error) => publish(began, Err(error)),
            }
        }
        if let Some(service) = client.as_mut() {
            if requested || std::mem::take(&mut service.transport.dirty) {
                let began = epoch();
                let result = service.read().map(snapshot);
                publish(began, result);
            }
            if service.transport.connection.is_closed() {
                client = None;
                continue;
            }
            if !service.transport.connection.has_buffered_message() && !service.transport.dirty {
                let began = epoch();
                if let Err(error) = service.transport.wait(Some(wake), None) {
                    if error != Error::Cancelled {
                        publish(began, Err(error));
                    }
                    client = None;
                    continue;
                }
            }
            let began = epoch();
            match service.transport.connection.receive() {
                Ok(messages) => {
                    for message in messages {
                        service.transport.signal(&message);
                    }
                }
                Err(_) => {
                    publish(began, Err(Error::Unavailable));
                    client = None;
                }
            }
        } else {
            use seeddesk_wait::{first_ready, Forever, Interest};
            let _ = first_ready(
                &[
                    (stop.as_fd(), Interest::Readable),
                    (wake.as_fd(), Interest::Readable),
                ],
                &Forever,
            );
        }
    }
}

#[cfg(test)]
#[path = "user_profile/tests.rs"]
mod tests;
