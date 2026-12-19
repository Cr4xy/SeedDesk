//! Device controls: how a program that knows one kind of hardware offers that
//! hardware's own settings to Settings' Sound page.
//!
//! Some devices carry settings the sound server knows nothing about: a
//! microphone's own gain, its monitor mix, its lights. SeedDesk speaks no
//! device's private protocol. An app that does — a *driver*, usually the
//! windowless background half of an asset repository's app — describes each
//! device it found as data: its name, the USB device it is, and its controls,
//! modelled on the kernel's sound-card control elements (a number with a
//! range, step and unit, a switch, a choice among named values) plus a colour
//! and a line of read-only text. Settings draws them beside the sound card the
//! same cable carries, with its own shared controls, and sends back what the
//! person changes. Settings never learns what any value means to the device.
//!
//! # The channel
//!
//! The driver declares the app IPC channel [`CHANNEL`] in its manifest
//! (`app_ipc = ["device-controls"]`). Its sandbox then holds the channel's
//! directory, and the driver listens there on one Unix socket named for its
//! application identifier ([`Server::bind_for`]). Settings, which runs outside
//! any sandbox, finds every socket in the same directory below the session
//! home ([`channel_directory`], [`endpoints`]) and connects to each. Every app
//! declaring the channel shares that directory, so a socket's name says which
//! driver put it there and nothing more: Settings shows what a socket offers
//! as that driver's, opens only sockets owned by its own account, and never
//! follows a link.
//!
//! # The conversation
//!
//! One JSON value per line, at most [`MAX_LINE_BYTES`] bytes each way. Settings
//! speaks first with [`ToDriver::Hello`], naming the schema and the interface
//! language it wants labels in, and may say hello again when that language
//! changes. The driver answers every hello, and every change on a device, with
//! the whole of what it offers: [`FromDriver::Devices`]. Settings asks for one
//! change at a time with [`ToDriver::Set`], numbered by itself; the driver
//! answers each with [`FromDriver::Outcome`] and then states its devices again,
//! naming in `applied` the highest number whose change that statement already
//! includes. A value the person moved therefore stays where they put it until
//! a statement that includes it arrives, and a refused change says why.
//!
//! Everything a driver states is checked against the bounds below before it is
//! used ([`FromDriver::decode`]); a statement outside them ends the connection.
//! The driver checks a change against its own statement of the control
//! ([`Device::accepts`]) before it touches the device.

use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::wait::Interest;

pub const SCHEMA: u32 = 1;
/// The app IPC channel a driver declares, and the directory both ends meet in.
pub const CHANNEL: &str = "device-controls";
const CHANNELS_BELOW_HOME: &str = ".local/state/seeddesk/app-ipc";
/// What the sandbox names the launch's app IPC channels' directory in.
const CHANNELS_ENVIRONMENT: &str = "SEEDDESK_APP_IPC_DIR";
pub const SOCKET_SUFFIX: &str = ".sock";

pub const MAX_LINE_BYTES: usize = 256 * 1024;
pub const MAX_DEVICES: usize = 16;
pub const MAX_GROUPS: usize = 16;
/// The most controls one device offers, over all its groups.
pub const MAX_CONTROLS: usize = 64;
pub const MAX_CHOICES: usize = 32;
/// The longest label, name, problem or text value, in bytes.
pub const MAX_TEXT_BYTES: usize = 512;
pub const MAX_ID_BYTES: usize = 64;
pub const MAX_DECIMALS: u8 = 3;
/// The most drivers Settings follows at once, and the most connections one
/// driver serves.
pub const MAX_PEERS: usize = 16;
/// The most bytes waiting to be written to one peer before it counts as gone.
const MAX_PENDING_BYTES: usize = 4 * MAX_LINE_BYTES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ToDriver {
    /// First line on a connection, and re-sent when UI language changes.
    /// `language` is a tag like `de` or `pt_BR`; drivers may fall back to English.
    Hello { schema: u32, language: String },
    /// Set one control of one device. `request` is Settings' own number,
    /// increasing within the connection.
    Set {
        request: u64,
        device: String,
        control: String,
        value: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FromDriver {
    /// Every device the driver offers, as it stands now. `applied` is the
    /// highest request of this connection whose change this statement
    /// includes, or zero.
    Devices { applied: u64, devices: Vec<Device> },
    /// What became of one request: nothing when it was carried out, else why
    /// not, in the language the connection asked for.
    Outcome {
        request: u64,
        failure: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// Stable for as long as the device stays plugged in.
    pub id: String,
    pub name: String,
    /// Which USB device it is, so Settings can place it beside the sound card
    /// the same cable carries.
    pub usb: Option<Usb>,
    /// Why its controls cannot be offered right now, in place of them.
    pub problem: Option<String>,
    pub groups: Vec<Group>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usb {
    /// The device's directory below `/sys/devices`, without links: the
    /// directory a sound card's own `device` link leads to.
    pub sysfs: String,
    /// The serial its USB descriptor states, which may be empty.
    pub serial: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// Empty for controls that need no heading.
    pub label: String,
    pub controls: Vec<Control>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    /// Unique within the device.
    pub id: String,
    pub label: String,
    /// Whether the person may change it now. A control the device is setting
    /// by itself (a gain it chooses on its own) is shown, not offered.
    pub enabled: bool,
    pub kind: Kind,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Kind {
    /// A whole number of `10^-decimals` units from `minimum` to `maximum`,
    /// reachable from `minimum` in steps of `step`.
    Integer {
        minimum: i64,
        maximum: i64,
        step: i64,
        decimals: u8,
        unit: Unit,
    },
    Boolean,
    Choice {
        choices: Vec<Choice>,
    },
    Colour,
    /// A line of text the device states and nobody sets: a firmware version,
    /// a serial.
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    None,
    Percent,
    Decibel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    /// Unique within the control.
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Value {
    Integer(i64),
    Boolean(bool),
    /// The identifier of one of the control's choices.
    Choice(String),
    Colour(Rgb),
    Text(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    #[must_use]
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

fn refuse<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(why.into()))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES && !text.chars().any(char::is_control)
}

fn valid_language(language: &str) -> bool {
    !language.is_empty()
        && language.len() <= 16
        && language
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || byte == b'_')
}

fn check_text(what: &str, text: &str) -> Result<(), Refusal> {
    if valid_text(text) {
        Ok(())
    } else {
        refuse(format!(
            "{what} is longer than {MAX_TEXT_BYTES} bytes or not one line"
        ))
    }
}

fn check_id(what: &str, id: &str) -> Result<(), Refusal> {
    if valid_id(id) {
        Ok(())
    } else {
        refuse(format!(
            "{what} {id:?} is not lowercase letters, digits and single hyphens of at most {MAX_ID_BYTES} bytes"
        ))
    }
}

impl Kind {
    fn check(&self) -> Result<(), Refusal> {
        match self {
            Self::Integer {
                minimum,
                maximum,
                step,
                decimals,
                ..
            } => {
                if minimum > maximum {
                    return refuse("a number's minimum is above its maximum");
                }
                if *step <= 0 {
                    return refuse("a number's step is not positive");
                }
                if *decimals > MAX_DECIMALS {
                    return refuse(format!(
                        "a number has more than {MAX_DECIMALS} decimal places"
                    ));
                }
                Ok(())
            }
            Self::Choice { choices } => {
                if choices.is_empty() || choices.len() > MAX_CHOICES {
                    return refuse(format!("a choice offers none or more than {MAX_CHOICES}"));
                }
                for (index, choice) in choices.iter().enumerate() {
                    check_id("a choice", &choice.id)?;
                    check_text("a choice's label", &choice.label)?;
                    if choices[..index].iter().any(|other| other.id == choice.id) {
                        return refuse(format!("a choice repeats {:?}", choice.id));
                    }
                }
                Ok(())
            }
            Self::Boolean | Self::Colour | Self::Text => Ok(()),
        }
    }

    #[must_use]
    pub fn holds(&self, value: &Value) -> bool {
        match (self, value) {
            (
                Self::Integer {
                    minimum,
                    maximum,
                    step,
                    ..
                },
                Value::Integer(number),
            ) => {
                (minimum..=maximum).contains(&number)
                    && (i128::from(*number) - i128::from(*minimum)) % i128::from(*step) == 0
            }
            (Self::Boolean, Value::Boolean(_)) | (Self::Colour, Value::Colour(_)) => true,
            (Self::Choice { choices }, Value::Choice(id)) => {
                choices.iter().any(|choice| choice.id == *id)
            }
            (Self::Text, Value::Text(text)) => valid_text(text),
            _ => false,
        }
    }

    #[must_use]
    pub const fn settable(&self) -> bool {
        !matches!(self, Self::Text)
    }
}

impl Device {
    pub fn check(&self) -> Result<(), Refusal> {
        check_id("a device", &self.id)?;
        check_text("a device's name", &self.name)?;
        if let Some(problem) = &self.problem {
            check_text("a device's problem", problem)?;
        }
        if let Some(usb) = &self.usb {
            if !usb.sysfs.starts_with("/sys/devices/")
                || usb.sysfs.contains("/../")
                || usb.sysfs.ends_with("/..")
            {
                return refuse("a device's USB directory is not below /sys/devices");
            }
            check_text("a device's USB directory", &usb.sysfs)?;
            check_text("a device's USB serial", &usb.serial)?;
        }
        if self.groups.len() > MAX_GROUPS {
            return refuse(format!(
                "a device has more than {MAX_GROUPS} groups of controls"
            ));
        }
        let mut seen: Vec<&str> = Vec::new();
        for group in &self.groups {
            check_text("a group's label", &group.label)?;
            for control in &group.controls {
                check_id("a control", &control.id)?;
                check_text("a control's label", &control.label)?;
                control.kind.check()?;
                if !control.kind.holds(&control.value) {
                    return refuse(format!(
                        "control {:?} holds a value its kind cannot",
                        control.id
                    ));
                }
                if seen.contains(&control.id.as_str()) {
                    return refuse(format!("a device repeats control {:?}", control.id));
                }
                seen.push(&control.id);
                if seen.len() > MAX_CONTROLS {
                    return refuse(format!("a device has more than {MAX_CONTROLS} controls"));
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn control(&self, id: &str) -> Option<&Control> {
        self.groups
            .iter()
            .flat_map(|group| &group.controls)
            .find(|control| control.id == id)
    }

    #[must_use]
    pub fn accepts(&self, id: &str, value: &Value) -> bool {
        self.problem.is_none()
            && self.control(id).is_some_and(|control| {
                control.enabled && control.kind.settable() && control.kind.holds(value)
            })
    }
}

impl ToDriver {
    #[must_use]
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(line: &[u8]) -> Result<Self, Refusal> {
        if line.len() > MAX_LINE_BYTES {
            return refuse("a line is too long");
        }
        let message: Self = serde_json::from_slice(line)
            .map_err(|error| Refusal(format!("a line is not a request: {error}")))?;
        match &message {
            Self::Hello { schema, language } => {
                if *schema != SCHEMA {
                    return refuse(format!("schema {schema} is not {SCHEMA}"));
                }
                if !valid_language(language) {
                    return refuse("the language is not an interface-language tag");
                }
            }
            Self::Set {
                device,
                control,
                value,
                ..
            } => {
                check_id("a device", device)?;
                check_id("a control", control)?;
                if let Value::Text(text) | Value::Choice(text) = value {
                    check_text("a value", text)?;
                }
            }
        }
        Ok(message)
    }
}

impl FromDriver {
    #[must_use]
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(line: &[u8]) -> Result<Self, Refusal> {
        if line.len() > MAX_LINE_BYTES {
            return refuse("a line is too long");
        }
        let message: Self = serde_json::from_slice(line)
            .map_err(|error| Refusal(format!("a line is not a statement: {error}")))?;
        message.check()?;
        Ok(message)
    }

    pub fn check(&self) -> Result<(), Refusal> {
        match self {
            Self::Devices { devices, .. } => {
                if devices.len() > MAX_DEVICES {
                    return refuse(format!("more than {MAX_DEVICES} devices"));
                }
                for (index, device) in devices.iter().enumerate() {
                    device.check()?;
                    if devices[..index].iter().any(|other| other.id == device.id) {
                        return refuse(format!("device {:?} is stated twice", device.id));
                    }
                }
                Ok(())
            }
            Self::Outcome { failure, .. } => match failure {
                Some(failure) => check_text("a failure", failure),
                None => Ok(()),
            },
        }
    }
}

#[must_use]
pub fn channel_directory(home: &Path) -> PathBuf {
    home.join(CHANNELS_BELOW_HOME).join(CHANNEL)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// The socket's name without [`SOCKET_SUFFIX`]: the driver's application
    /// identifier, by its own account.
    pub name: String,
    pub path: PathBuf,
}

/// Lists up to `MAX_PEERS` driver sockets in `directory` matching `<id><SOCKET_SUFFIX>`,
/// skipping symlinks and other accounts' files; a missing directory returns empty.
pub fn endpoints(directory: &Path) -> io::Result<Vec<Endpoint>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let me = rustix::process::geteuid().as_raw();
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().and_then(|file| {
            file.strip_suffix(SOCKET_SUFFIX)
                .filter(|name| valid_id(name))
                .map(str::to_owned)
        }) else {
            continue;
        };
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.file_type().is_socket() || std::os::unix::fs::MetadataExt::uid(&metadata) != me
        {
            continue;
        }
        found.push(Endpoint {
            name,
            path: entry.path(),
        });
    }
    found.sort_by(|left, right| left.name.cmp(&right.name));
    found.truncate(MAX_PEERS);
    Ok(found)
}

#[derive(Default)]
struct Lines {
    input: Vec<u8>,
    output: Vec<u8>,
}

enum Reading<T> {
    Lines(Vec<T>),
    Gone(Option<Refusal>),
}

impl Lines {
    fn read<T>(
        &mut self,
        stream: &mut UnixStream,
        decode: impl Fn(&[u8]) -> Result<T, Refusal>,
    ) -> Reading<T> {
        let mut bytes = [0; 16 * 1024];
        let mut decoded = Vec::new();
        loop {
            match stream.read(&mut bytes) {
                // Deliver decoded lines before reporting EOF; the next read will see Ok(0) again
                // and return Gone.
                Ok(0) if !decoded.is_empty() => return Reading::Lines(decoded),
                Ok(0) => return Reading::Gone(None),
                Ok(read) => {
                    self.input.extend_from_slice(&bytes[..read]);
                    while let Some(end) = self.input.iter().position(|byte| *byte == b'\n') {
                        let line: Vec<u8> = self.input.drain(..=end).collect();
                        match decode(&line[..end]) {
                            Ok(message) => decoded.push(message),
                            Err(refusal) => return Reading::Gone(Some(refusal)),
                        }
                    }
                    if self.input.len() > MAX_LINE_BYTES {
                        return Reading::Gone(Some(Refusal("a line is too long".into())));
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    return Reading::Lines(decoded);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Reading::Gone(None),
            }
        }
    }

    fn send(&mut self, stream: &mut UnixStream, line: &str) -> io::Result<()> {
        if line.len() > MAX_LINE_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "a line is too long for the device-controls channel",
            ));
        }
        self.output.extend_from_slice(line.as_bytes());
        self.output.push(b'\n');
        self.flush(stream)
    }

    fn flush(&mut self, stream: &mut UnixStream) -> io::Result<()> {
        while !self.output.is_empty() {
            match stream.write(&self.output) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => {
                    self.output.drain(..written);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if self.output.len() > MAX_PENDING_BYTES {
            return Err(io::Error::new(
                ErrorKind::OutOfMemory,
                "the peer reads too slowly",
            ));
        }
        Ok(())
    }

    fn interest(&self) -> Interest {
        if self.output.is_empty() {
            Interest::Readable
        } else {
            Interest::Writable
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    Said(Vec<FromDriver>),
    Gone(Option<Refusal>),
}

pub struct Connection {
    stream: UnixStream,
    lines: Lines,
}

impl Connection {
    /// Connects to `endpoint` without following a symlink swapped in after discovery
    /// and sends Hello; errors if unowned by this account or not listening.
    pub fn open(endpoint: &Endpoint, language: &str) -> io::Result<Self> {
        let pinned = rustix::fs::open(
            &endpoint.path,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        let metadata = rustix::fs::fstat(&pinned)?;
        if rustix::fs::FileType::from_raw_mode(metadata.st_mode) != rustix::fs::FileType::Socket
            || metadata.st_uid != rustix::process::geteuid().as_raw()
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "the device-controls endpoint is not this account's socket",
            ));
        }
        // Connecting through the pinned descriptor reaches exactly the socket
        // that was checked, whatever has been renamed over its name since.
        // descriptor-path: in-process the path is connected to at once by this process and never handed to a child
        let stream = UnixStream::connect(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
        stream.set_nonblocking(true)?;
        let mut connection = Self {
            stream,
            lines: Lines::default(),
        };
        connection.send(&ToDriver::Hello {
            schema: SCHEMA,
            language: language.to_owned(),
        })?;
        Ok(connection)
    }

    /// Sends `message` non-blockingly, buffering unsent bytes; errors if driver is gone or reads
    /// too slowly.
    pub fn send(&mut self, message: &ToDriver) -> io::Result<()> {
        self.lines.send(&mut self.stream, &message.encode())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.lines.flush(&mut self.stream)
    }

    pub fn hear(&mut self) -> Heard {
        match self.lines.read(&mut self.stream, FromDriver::decode) {
            Reading::Lines(said) => Heard::Said(said),
            Reading::Gone(why) => Heard::Gone(why),
        }
    }

    #[must_use]
    pub fn interest(&self) -> Interest {
        self.lines.interest()
    }
}

impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Peer(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A peer said hello: answer it with [`Server::state`].
    Hello { peer: Peer },
    /// A peer asks for a change: carry it out or refuse it, and answer with
    /// [`Server::answer`].
    Set {
        peer: Peer,
        request: u64,
        device: String,
        control: String,
        value: Value,
    },
}

struct Served {
    peer: Peer,
    stream: UnixStream,
    lines: Lines,
    /// The language it last asked for, once it has said hello.
    language: Option<String>,
}

/// Non-blocking driver listener and peer set: wait on `descriptors()`, then drive I/O with
/// `serve()`.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    peers: Vec<Served>,
    next: u64,
}

impl Server {
    /// Listens for `application_id` in the launch's `CHANNEL` directory;
    /// errors if the app manifest did not declare the channel or binding fails.
    pub fn bind_for(application_id: &str) -> io::Result<Self> {
        let channels = std::env::var_os(CHANNELS_ENVIRONMENT).ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                "this launch holds no app IPC channel; declare app_ipc = [\"device-controls\"]",
            )
        })?;
        Self::bind_in(&Path::new(&channels).join(CHANNEL), application_id)
    }

    /// Listens for `application_id` in `directory`, replacing only a stale socket
    /// while refusing and leaving untouched any non-socket entry of that name.
    pub fn bind_in(directory: &Path, application_id: &str) -> io::Result<Self> {
        if !valid_id(application_id) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "the application identifier cannot name a device-controls socket",
            ));
        }
        let path = directory.join(format!("{application_id}{SOCKET_SUFFIX}"));
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(&path)?,
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::AlreadyExists,
                    "something other than a socket has the device-controls socket's name",
                ))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // Bound through the directory's own descriptor, so a long directory
        // path never meets the kernel's limit on a socket's address.
        let pinned = rustix::fs::open(
            directory,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        // Bind under a hidden temp name and rename after listen() so hosts watching the directory
        // never connect before listen.
        static BINDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let binding = format!(
            ".{application_id}.binding-{}-{}",
            std::process::id(),
            BINDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        // descriptor-path: in-process the path is bound at once by this process and never handed to a child
        let listener =
            UnixListener::bind(format!("/proc/self/fd/{}/{binding}", pinned.as_raw_fd()))?;
        if let Err(error) = rustix::fs::renameat_with(
            &pinned,
            binding.as_str(),
            &pinned,
            format!("{application_id}{SOCKET_SUFFIX}").as_str(),
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            let _ = rustix::fs::unlinkat(&pinned, binding.as_str(), rustix::fs::AtFlags::empty());
            return Err(if error == rustix::io::Errno::EXIST {
                io::Error::new(
                    ErrorKind::AddrInUse,
                    "another driver took the device-controls socket's name meanwhile",
                )
            } else {
                error.into()
            });
        }
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            peers: Vec::new(),
            next: 0,
        })
    }

    #[must_use]
    pub fn descriptors(&self) -> Vec<(BorrowedFd<'_>, Interest)> {
        let mut descriptors = vec![(self.listener.as_fd(), Interest::Readable)];
        descriptors.extend(
            self.peers
                .iter()
                .map(|served| (served.stream.as_fd(), served.lines.interest())),
        );
        descriptors
    }

    /// Accepts whoever is waiting, reads every peer and writes what is kept,
    /// without waiting, and answers what was asked in the order it was.
    /// A peer that breaks the conversation is let go.
    pub fn serve(&mut self) -> Vec<Asked> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.peers.len() >= MAX_PEERS || stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    self.next += 1;
                    self.peers.push(Served {
                        peer: Peer(self.next),
                        stream,
                        lines: Lines::default(),
                        language: None,
                    });
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let mut asked = Vec::new();
        self.peers.retain_mut(|served| {
            if served.lines.flush(&mut served.stream).is_err() {
                return false;
            }
            match served.lines.read(&mut served.stream, ToDriver::decode) {
                Reading::Gone(_) => false,
                Reading::Lines(lines) => {
                    for line in lines {
                        match line {
                            ToDriver::Hello { language, .. } => {
                                served.language = Some(language);
                                asked.push(Asked::Hello { peer: served.peer });
                            }
                            ToDriver::Set {
                                request,
                                device,
                                control,
                                value,
                            } => {
                                // A change before a hello is no conversation.
                                if served.language.is_none() {
                                    return false;
                                }
                                asked.push(Asked::Set {
                                    peer: served.peer,
                                    request,
                                    device,
                                    control,
                                    value,
                                });
                            }
                        }
                    }
                    true
                }
            }
        });
        asked
    }

    /// Every peer that has said hello, with the language it asked for.
    #[must_use]
    pub fn peers(&self) -> Vec<(Peer, String)> {
        self.peers
            .iter()
            .filter_map(|served| Some((served.peer, served.language.clone()?)))
            .collect()
    }

    /// Tells `peer` what the driver offers. A peer that has gone, or reads
    /// too slowly, is let go.
    pub fn state(&mut self, peer: Peer, statement: &FromDriver) {
        self.say(peer, statement);
    }

    pub fn answer(&mut self, peer: Peer, request: u64, failure: Option<String>) {
        self.say(peer, &FromDriver::Outcome { request, failure });
    }

    fn say(&mut self, peer: Peer, statement: &FromDriver) {
        let line = statement.encode();
        self.peers.retain_mut(|served| {
            served.peer != peer || served.lines.send(&mut served.stream, &line).is_ok()
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
#[path = "device_controls_tests.rs"]
mod tests;
