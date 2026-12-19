//! Bounded clients for the existing local CUPS scheduler. No spooler is started.
//! Mutations are never retried: a lost submission reply means an uncertain job.
// Every clock this crate reads is a deadline on a real printer, the scheduler
// or a helper process, or a measurement of one. The crate is shared with
// repository apps, so it cannot reach `seeddesk::clock`. Headless printing
// tests use a private IPP peer; these transport deadlines still measure real
// I/O. The desktop portal's consent expiry uses its controlled clock.
#![allow(clippy::disallowed_methods)]
mod administration;
mod attention;
mod ipp;
pub use administration::{
    AdministrationError, AdministrationFailure, QueueIdentity, SchedulerIdentity,
};
pub use attention::{AttentionTracker, AttentionUpdate, JobAttention, JobIdentity, Retirement};
mod mdns;
pub use mdns::{browse, Advertised};
mod page_selection;
mod process;
pub use ipp::{Attribute, Client, IppResponse, DEVICE_SEARCH};
pub use page_selection::{PageRange, PageSelection};
pub use process::{run_bounded, set_preferences};
/// Waiting for the event itself rather than sleeping (`crates/seeddesk-wait/`),
/// for the spooler fixture every app that prints uses in its tests, which
/// reaches SeedDesk only through this crate.
pub use seeddesk_wait as wait;
// The spooler fixture names this crate as its users do.
#[cfg(any(test, feature = "test-support"))]
extern crate self as seeddesk_printing;

/// Spooler fixture and one-page test PDF exposed via feature flag so printing apps' tests can
/// import them without knowing this crate's file path.
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use super::spooler_fixture::Fixture;
    pub const DOCUMENT: &[u8] = include_bytes!("../tests/document.pdf");
}
#[cfg(any(test, feature = "test-support"))]
#[path = "../tests/support/mod.rs"]
mod spooler_fixture;

use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io,
    io::Write,
    os::unix::fs::FileExt,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const MAX_PRINTERS: usize = 64;
pub const MAX_JOBS: usize = 128;
pub const MAX_VALUES: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Printer {
    pub name: String,
    /// The exact scheduler and its `printer-id` for this queue, when the
    /// reply identified both. A queue name alone never authorizes an
    /// administrative mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<QueueIdentity>,
    pub state: String,
    /// Optional owned presentation from the numeric IPP producer. Legacy and
    /// external states have none and remain byte-for-byte displayable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_presentation: Option<StatePresentation>,
    pub accepting: bool,
    pub media: Vec<String>,
    pub sides: Vec<String>,
    pub color: Vec<String>,
    pub formats: Vec<String>,
    pub max_copies: u32,
    pub defaults: Options,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    pub media: String,
    pub sides: String,
    pub color: String,
    pub copies: u32,
}

impl Printer {
    pub fn supports(&self, options: &Options) -> bool {
        let supported =
            |value: &str, list: &[String]| value.is_empty() || list.iter().any(|v| v == value);
        valid_name(&self.name)
            && (1..=self.max_copies.min(99)).contains(&options.copies)
            && supported(&options.media, &self.media)
            && supported(&options.sides, &self.sides)
            && supported(&options.color, &self.color)
    }

    pub fn valid(&self) -> bool {
        let list = |values: &[String]| {
            values.len() <= MAX_VALUES && values.iter().all(|v| valid_keyword(v))
        };
        valid_name(&self.name)
            && self.state.len() <= 256
            && !self.state.chars().any(char::is_control)
            && (1..=99).contains(&self.max_copies)
            && list(&self.media)
            && list(&self.sides)
            && list(&self.color)
            && list(&self.formats)
            && self.supports(&self.defaults)
    }
}

/// A printer a search found, and the address a driverless queue for it would
/// use. Nothing about it is configured until the person adds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// What the printer calls itself, or an empty string when the search that
    /// found it reported no name.
    pub model: String,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u32,
    pub destination: String,
    /// A supplied display label, never an action identity or a filename.
    #[serde(default)]
    pub name: String,
    pub state: String,
    /// Optional owned presentation from the numeric IPP producer. Legacy and
    /// external states have none and remain byte-for-byte displayable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_presentation: Option<StatePresentation>,
    pub completed_sheets: Option<u32>,
    pub total_sheets: Option<u32>,
    pub active: bool,
}

impl Job {
    pub fn can_hold(&self) -> bool {
        self.active
            && self.state_presentation.is_some_and(|s| {
                matches!(
                    s.base,
                    StateBase::Queued | StateBase::Printing | StateBase::Stopped
                )
            })
    }
    pub fn can_release(&self) -> bool {
        self.active
            && self
                .state_presentation
                .is_some_and(|s| s.base == StateBase::Held)
    }
}

/// IPP names are bounded labels. The complete document stays in its snapshot.
/// CUPS accepts at most 255 UTF-8 octets for a nameWithoutLanguage.
pub fn job_name(title: &str) -> String {
    let mut name = String::new();
    for c in title.trim().chars().filter(|c| !c.is_control()) {
        if name.len() + c.len_utf8() > 255 {
            break;
        }
        name.push(c);
    }
    if name.is_empty() {
        "Application document".into()
    } else {
        name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub printers: Vec<Printer>,
    pub jobs: Vec<Job>,
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Invalid,
    Unauthorized,
    Unsupported,
    Gone,
    Refused,
    Cancelled,
    Uncertain,
    DocumentTimeout,
    DocumentRead,
    DocumentStorage,
    DocumentSpace,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "Printing is unavailable. Check that the CUPS printing service is installed and running, then refresh.",
            Self::DocumentRead => "The document could not be read completely. Save a local PDF and try again.",
            Self::DocumentStorage => "The temporary print document could not be stored. Check free disk space and the cache directory, then try again.",
            Self::DocumentSpace => "There is not enough free disk space to prepare the document for printing. Free up some space, then try again.",
            Self::DocumentTimeout => "The document could not be read in time. Save a local PDF and try again.",
            Self::Invalid => "The printer address, job, document or print settings are invalid.",
            Self::Unauthorized => "The printing service needs authorization. Use the Printers page in Settings to check the queue or ask its administrator for access.",
            Self::Unsupported => "The document format or print settings are unsupported. Use a PDF document and choose options reported by the selected queue.",
            Self::Gone => "That printer or job is no longer available. Refresh the list.",
            Self::Refused => "The printing service refused the request. Check whether the queue is stopped or accepting jobs.",
            Self::Cancelled => "Printing was cancelled before submission.",
            Self::Uncertain => "The service disconnected before confirming the result. Check the queue on the Printers page in Settings before printing again; another attempt could print a second copy.",
        })
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 127
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && !name.starts_with('-')
        && name != "."
        && name != ".."
}

pub fn valid_keyword(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 127
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
}

/// PWG self-describing media names carry dimensions in millimetres or inches.
/// Unknown legacy names are not offered as a page-setup capability.
pub fn media_size(name: &str) -> Option<(f64, f64)> {
    let dimensions = name.rsplit_once('_')?.1;
    let (dimensions, scale) = if let Some(mm) = dimensions.strip_suffix("mm") {
        (mm, 1.0)
    } else {
        (dimensions.strip_suffix("in")?, 25.4)
    };
    let (width, height) = dimensions.split_once('x')?;
    let width = width.parse::<f64>().ok()? * scale;
    let height = height.parse::<f64>().ok()? * scale;
    ((1.0..=2000.0).contains(&width) && (1.0..=2000.0).contains(&height)).then_some((width, height))
}

pub fn paper_label(value: &str) -> String {
    let name = value.split('_').nth(1).unwrap_or(value);
    if let Some((width, height)) = media_size(value) {
        format!("{} ({width:.1} × {height:.1} mm)", name.to_uppercase())
    } else if value.is_empty() {
        "Printer default".into()
    } else {
        value.replace('_', " ")
    }
}
pub fn sides_label(value: &str) -> &str {
    match value {
        "one-sided" => "One-sided",
        "two-sided-long-edge" => "Two-sided, long edge",
        "two-sided-short-edge" => "Two-sided, short edge",
        "" => "Printer default",
        _ => value,
    }
}
pub fn color_label(value: &str) -> &str {
    match value {
        "color" => "Color",
        "monochrome" => "Black and white",
        "auto" => "Automatic",
        "bi-level" => "Black and white, no gray",
        "" => "Printer default",
        _ => value,
    }
}

/// Concurrently search the scheduler, DNS-SD daemon, and local links for actual IPP endpoints
/// (never guessing from legacy transports); local ads also resolve .local hosts when the system
/// resolver cannot.
pub fn discover(client: &Client) -> Result<Vec<Device>, Error> {
    let (scheduler, advertised, local) = std::thread::scope(|scope| {
        let advertised = scope.spawn(process::advertised_printers);
        let local = scope.spawn(mdns::discover);
        let scheduler = client.devices();
        (
            scheduler,
            advertised.join().unwrap_or(Err(Error::Unavailable)),
            local.join().unwrap_or(Err(Error::Unavailable)),
        )
    });
    merge_local(scheduler, advertised, local)
}

fn merge_local(
    scheduler: Result<Vec<Device>, Error>,
    advertised: Result<Vec<Device>, Error>,
    local: Result<mdns::Discovery, Error>,
) -> Result<Vec<Device>, Error> {
    let reported = merge(scheduler, advertised);
    match local {
        Ok(local) => {
            let reported = reported.map(|mut devices| {
                for device in &mut devices {
                    local.resolve(device);
                }
                devices
            });
            merge(reported, Ok(local.devices))
        }
        Err(error) => merge(reported, Err(error)),
    }
}

fn merge(
    scheduler: Result<Vec<Device>, Error>,
    advertised: Result<Vec<Device>, Error>,
) -> Result<Vec<Device>, Error> {
    let mut devices = match (scheduler, advertised) {
        (Err(scheduler), Err(advertised)) => {
            // A service that is running and refused the search says something
            // the person can act on; one that is not running does not.
            return Err(if scheduler == Error::Unavailable {
                advertised
            } else {
                scheduler
            });
        }
        (scheduler, advertised) => scheduler
            .unwrap_or_default()
            .into_iter()
            .chain(advertised.unwrap_or_default())
            .collect::<Vec<_>>(),
    };
    // Named entries first: the name is how a person recognizes their printer.
    devices.sort_by(|a, b| {
        (a.model.is_empty(), &a.model, &a.address).cmp(&(b.model.is_empty(), &b.model, &b.address))
    });
    let mut seen = std::collections::BTreeSet::new();
    devices.retain(|device| seen.insert(device.address.clone()));
    devices.truncate(MAX_PRINTERS);
    Ok(devices)
}

/// Keep only reported IPP transports. An SNMP/raw/LPD result establishes
/// neither IPP support nor its host, port or resource path.
fn driverless_address(uri: &str) -> Option<String> {
    valid_address(uri).then(|| uri.to_owned())
}

fn device_label(text: &str) -> String {
    let text = text.trim();
    let mut label = String::new();
    for character in text.chars().filter(|c| !c.is_control()) {
        if label.chars().count() == 72 {
            label.push('…');
            break;
        }
        label.push(character);
    }
    label
}

/// Only driverless IPP transports can be added. Credentials never enter a URI.
pub fn valid_address(address: &str) -> bool {
    let Some(rest) = address
        .strip_prefix("ipp://")
        .or_else(|| address.strip_prefix("ipps://"))
    else {
        return false;
    };
    let Some((authority, resource)) = rest.split_once('/') else {
        return false;
    };
    if address.len() > 1024
        || authority.is_empty()
        || resource.is_empty()
        || address
            .bytes()
            .any(|b| b <= 32 || b >= 127 || b"@?#%\\\"'".contains(&b))
    {
        return false;
    }
    let (host, port) = if authority.starts_with('[') {
        let Some((host, tail)) = authority.split_once(']') else {
            return false;
        };
        if host[1..].parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        (
            host,
            tail.strip_prefix(':')
                .or_else(|| tail.is_empty().then_some("")),
        )
    } else {
        let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            return false;
        }
        (host, Some(port))
    };
    !host.is_empty()
        && port.is_some_and(|p| p.is_empty() || p.parse::<u16>().is_ok_and(|p| p > 0))
        && !resource.split('/').any(|p| p == "." || p == "..")
}

/// A complete private PDF, owned until its one print operation ends.
/// The anonymous file is never exposed for writing after construction.
#[derive(Debug)]
pub struct DocumentSnapshot {
    file: File,
    length: u64,
    title: String,
    collate: Option<bool>,
}
impl DocumentSnapshot {
    pub fn with_title(mut self, title: &str) -> Self {
        self.title = job_name(title);
        self
    }
    pub fn with_collation(mut self, collate: Option<bool>) -> Self {
        self.collate = collate;
        self
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub const fn len(&self) -> u64 {
        self.length
    }
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
    pub fn read_at(&self, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
        self.file.read_at(bytes, offset)
    }

    /// Construct a generated PDF without retaining a document-sized buffer.
    pub fn generate(
        directory: &Path,
        write: impl FnOnce(&mut dyn Write) -> Result<(), String>,
    ) -> Result<Self, String> {
        let mut file = anonymous_document(directory).map_err(|e| e.to_string())?;
        write(&mut file)?;
        Self::finish(file).map_err(|e| e.to_string())
    }
    fn finish(file: File) -> Result<Self, Error> {
        let length = file.metadata().map_err(|_| Error::DocumentStorage)?.len();
        let mut header = [0; 5];
        file.read_exact_at(&mut header, 0)
            .map_err(|_| Error::DocumentRead)?;
        if &header != b"%PDF-" {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            file,
            length,
            title: job_name(""),
            collate: None,
        })
    }
}

fn anonymous_document(directory: &Path) -> Result<File, Error> {
    std::fs::create_dir_all(directory).map_err(|_| Error::DocumentStorage)?;
    loop {
        let mut random = [0u8; 16];
        let mut at = 0;
        while at < random.len() {
            // The kernel fills only the remaining bytes of this local buffer.
            let n =
                unsafe { libc::getrandom(random[at..].as_mut_ptr().cast(), random.len() - at, 0) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(Error::DocumentStorage);
            }
            if n == 0 {
                return Err(Error::DocumentStorage);
            }
            at += n as usize;
        }
        let name = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = directory.join(format!(".print-{name}"));
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::DocumentStorage)?;
        // A new owner-only inode, never inherited across exec.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(Error::DocumentStorage);
        }
        // Ownership was transferred by open; File closes it on every path.
        let file = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::unlink(path.as_ptr()) } != 0 {
            return Err(Error::DocumentStorage);
        }
        return Ok(file);
    }
}

/// The caller selects its own cache directory; no runtime-directory or tmp fallback.
pub fn cache_directory(name: &str) -> Result<PathBuf, Error> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".cache"))
        })
        .map(|p| p.join(name))
        .ok_or(Error::DocumentStorage)
}

/// Copy from offset zero without changing the caller's shared file offset.
/// Regular files only: pipes/devices cannot hold a portal worker indefinitely.
pub fn snapshot_document(
    file: &File,
    cancelled: &AtomicBool,
    directory: &Path,
) -> Result<DocumentSnapshot, Error> {
    snapshot_document_with(file, cancelled, directory, &allocate)
}

fn snapshot_document_with(
    file: &File,
    cancelled: &AtomicBool,
    directory: &Path,
    allocate: &dyn Fn(&File, libc::off_t) -> io::Result<()>,
) -> Result<DocumentSnapshot, Error> {
    let metadata = file.metadata().map_err(|_| Error::DocumentRead)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(Error::Invalid);
    }
    // Refuse anything else before a byte of it is reserved or copied.
    let mut header = [0; 5];
    if metadata.len() < header.len() as u64 {
        return Err(Error::Unsupported);
    }
    file.read_exact_at(&mut header, 0)
        .map_err(|_| Error::DocumentRead)?;
    if &header != b"%PDF-" {
        return Err(Error::Unsupported);
    }
    let mut target = anonymous_document(directory)?;
    reserve_document_space(&target, metadata.len(), allocate)?;
    copy_document_chunks(
        file,
        &mut target,
        metadata.len(),
        cancelled,
        &std::time::Instant::now,
    )?;
    let after = file.metadata().map_err(|_| Error::DocumentRead)?;
    if after.len() != metadata.len() || after.modified().ok() != metadata.modified().ok() {
        return Err(Error::DocumentRead);
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    DocumentSnapshot::finish(target)
}

fn copy_document_chunks(
    file: &File,
    target: &mut impl Write,
    length: u64,
    cancelled: &AtomicBool,
    now: &dyn Fn() -> std::time::Instant,
) -> Result<(), Error> {
    let mut chunk = [0; 64 * 1024];
    let mut offset = 0u64;
    let mut progressed = now();
    let budget = std::time::Duration::from_secs(5);
    while offset < length {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if now().duration_since(progressed) >= budget {
            return Err(Error::DocumentTimeout);
        }
        let size = (length - offset).min(chunk.len() as u64) as usize;
        let read = file
            .read_at(&mut chunk[..size], offset)
            .map_err(|_| Error::DocumentRead)?;
        if now().duration_since(progressed) >= budget {
            return Err(Error::DocumentTimeout);
        }
        if read == 0 {
            return Err(Error::DocumentRead);
        }
        target
            .write_all(&chunk[..read])
            .map_err(|error| storage_error(&error))?;
        let finished = now();
        if finished.duration_since(progressed) >= budget {
            return Err(Error::DocumentTimeout);
        }
        offset += read as u64;
        progressed = finished;
    }
    Ok(())
}

/// Pre-allocate the full length before writing so oversized or sparse files fail immediately
/// instead of filling the disk; filesystems without pre-allocation still copy until a write runs
/// out of space.
fn reserve_document_space(
    target: &File,
    length: u64,
    allocate: &dyn Fn(&File, libc::off_t) -> io::Result<()>,
) -> Result<(), Error> {
    let length = libc::off_t::try_from(length).map_err(|_| Error::DocumentStorage)?;
    loop {
        let Err(error) = allocate(target, length) else {
            return Ok(());
        };
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(errno @ (libc::EOPNOTSUPP | libc::ENOSYS)) => {
                eprintln!("print_document_space_unreserved errno={errno}");
                return Ok(());
            }
            _ => return Err(storage_error(&error)),
        }
    }
}

/// The Linux primitive directly: libc's emulation would write a second
/// document's worth of zeros where a filesystem cannot reserve space.
fn allocate(file: &File, length: libc::off_t) -> io::Result<()> {
    // SAFETY: fallocate reserves space in this owned writable file for a
    // nonnegative range that fits the platform's file offsets.
    if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, length) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn storage_error(error: &io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => Error::DocumentSpace,
        _ => Error::DocumentStorage,
    }
}

/// Typed UI meaning captured before a numeric IPP state becomes a diagnostic string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateBase {
    Ready,
    Queued,
    Held,
    Printing,
    Stopped,
    QueueStopped,
    Cancelled,
    Failed,
    Completed,
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateReason {
    Offline,
    Authentication,
    PaperEmpty,
    PaperJam,
    SupplyEmpty,
    Unsupported,
    Resume,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatePresentation {
    pub base: StateBase,
    pub reason: Option<StateReason>,
}
impl StatePresentation {
    pub fn from_ipp(state: u32, reasons: &[String], job: bool) -> Self {
        let base = if job {
            match state {
                3 => StateBase::Queued,
                4 => StateBase::Held,
                5 => StateBase::Printing,
                6 => StateBase::Stopped,
                7 => StateBase::Cancelled,
                8 => StateBase::Failed,
                9 => StateBase::Completed,
                _ => StateBase::Unavailable,
            }
        } else {
            match state {
                3 => StateBase::Ready,
                4 => StateBase::Printing,
                5 => StateBase::QueueStopped,
                _ => StateBase::Unavailable,
            }
        };
        let reason = if reasons.iter().any(|r| {
            r.contains("offline") || r.contains("connecting-to-device") || r.contains("timed-out")
        }) {
            Some(StateReason::Offline)
        } else if reasons.iter().any(|r| r.contains("auth")) {
            Some(StateReason::Authentication)
        } else if reasons.iter().any(|r| r.contains("media-empty")) {
            Some(StateReason::PaperEmpty)
        } else if reasons.iter().any(|r| r.contains("media-jam")) {
            Some(StateReason::PaperJam)
        } else if reasons
            .iter()
            .any(|r| r.contains("toner-empty") || r.contains("marker-supply-empty"))
        {
            Some(StateReason::SupplyEmpty)
        } else if reasons
            .iter()
            .any(|r| r.contains("document-format") || r.contains("unsupported"))
        {
            Some(StateReason::Unsupported)
        } else if state == 5 && !job || state == 6 && job {
            Some(StateReason::Resume)
        } else if job && state == 8 {
            Some(StateReason::Failed)
        } else {
            None
        };
        Self { base, reason }
    }
}

/// Fixed English diagnostic representation, independent of interface language.
pub fn state_text(state: u32, reasons: &[String], job: bool) -> String {
    let presentation = StatePresentation::from_ipp(state, reasons, job);
    let base = match presentation.base {
        StateBase::Ready => "Ready",
        StateBase::Queued => "Queued",
        StateBase::Held => "Held",
        StateBase::Printing => "Printing",
        StateBase::Stopped => "Stopped",
        StateBase::QueueStopped => "Queue stopped",
        StateBase::Cancelled => "Cancelled",
        StateBase::Failed => "Failed",
        StateBase::Completed => "Completed",
        StateBase::Unavailable => "Status unavailable",
    };
    let detail = presentation.reason.map(|reason|match reason {
        StateReason::Offline => "Printer is offline or unreachable. Check its power and connection.",
        StateReason::Authentication => "The printer requires authentication. Ask the queue administrator for access.",
        StateReason::PaperEmpty => "Load paper in the printer.",
        StateReason::PaperJam => "Clear the printer's paper jam.",
        StateReason::SupplyEmpty => "Replace the empty ink or toner.",
        StateReason::Unsupported => "The document format or options are unsupported. Choose a supported queue and settings.",
        StateReason::Resume => "Ask the queue administrator to resume the printer.",
        StateReason::Failed => "The service could not print this job. Check the printer and queue before submitting again.",
    });
    match detail {
        Some(detail) => format!("{base}. {detail}"),
        None => base.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_preserves_ipp_endpoints_and_never_guesses_from_legacy_transports() {
        for uri in [
            "ipp://printer.local:8631/printers/color",
            "ipps://printer.local:443/ipp/print",
            "ipp://[2001:db8::1]:631/queue",
        ] {
            assert_eq!(driverless_address(uri).as_deref(), Some(uri));
        }
        for uri in [
            "socket://fixture-printer",
            "socket://192.0.2.42:9100",
            "lpd://192.0.2.42/BINARY_P1",
            "socket://[2001:db8::1]:9100",
            "dnssd://Example%20Laser%20100._ipp._tcp.local/?uuid=1",
            "usb://Example/Laser-100?serial=A1",
            "file:///dev/null",
            "beh:/1/3/5/socket://192.0.2.42",
            "ipp://user:secret@printer.local/ipp/print",
            "socket://",
            "socket:///queue",
        ] {
            assert_eq!(driverless_address(uri), None, "{uri}");
        }
    }

    fn device(model: &str, address: &str) -> Device {
        Device {
            model: model.into(),
            address: address.into(),
        }
    }

    #[test]
    fn one_search_failing_still_offers_what_the_other_one_found() {
        let advertised = vec![device("", "ipp://printer.local:631/ipp/print")];
        let scheduler = vec![device("Example Laser 100", "ipp://192.0.2.42/ipp/print")];
        assert_eq!(
            merge(Err(Error::Unauthorized), Ok(advertised.clone())),
            Ok(advertised.clone())
        );
        assert_eq!(
            merge(Ok(scheduler.clone()), Err(Error::Refused)),
            Ok(scheduler.clone())
        );
        assert_eq!(
            merge(Ok(scheduler), Ok(advertised)),
            Ok(vec![
                device("Example Laser 100", "ipp://192.0.2.42/ipp/print"),
                device("", "ipp://printer.local:631/ipp/print"),
            ])
        );
    }

    #[test]
    fn a_printer_both_searches_found_is_offered_once_under_its_name() {
        let same = "ipp://printer.local:631/ipp/print";
        assert_eq!(
            merge(
                Ok(vec![
                    device("Example Laser 100", same),
                    device("Office", "ipp://office.local:631/queue"),
                ]),
                Ok(vec![device("Study Brother", same), device("", same)]),
            ),
            Ok(vec![
                device("Example Laser 100", same),
                device("Office", "ipp://office.local:631/queue"),
            ])
        );
    }

    #[test]
    fn a_failed_search_reports_the_refusal_a_person_can_act_on() {
        assert_eq!(
            merge(Err(Error::Unauthorized), Err(Error::Unavailable)),
            Err(Error::Unauthorized)
        );
        assert_eq!(
            merge(Err(Error::Unavailable), Err(Error::Refused)),
            Err(Error::Refused)
        );
    }

    #[test]
    fn a_reported_name_is_reduced_to_something_a_window_can_show() {
        assert_eq!(device_label("  Example Laser 100  "), "Example Laser 100");
        assert_eq!(
            device_label("Example\u{7}Laser\r\n-100"),
            "ExampleLaser-100"
        );
        let long = device_label(&"ä".repeat(200));
        assert_eq!(long.chars().count(), 73);
        assert!(long.ends_with('…'));
        assert_eq!(device_label(""), "");
    }
    #[test]
    fn a_snapshot_chunk_exceeding_the_budget_during_read_or_write_times_out() {
        let mut source = anonymous_document(&std::env::temp_dir()).unwrap();
        source.write_all(b"%PDF-fixture").unwrap();
        for times in [vec![0, 0, 6], vec![0, 0, 1, 6]] {
            let base = std::time::Instant::now();
            let times = std::cell::RefCell::new(times.into_iter());
            let clock =
                || base + std::time::Duration::from_secs(times.borrow_mut().next().unwrap());
            let mut output = Vec::new();
            assert_eq!(
                copy_document_chunks(&source, &mut output, 12, &AtomicBool::new(false), &clock),
                Err(Error::DocumentTimeout)
            );
        }
    }

    #[test]
    fn individually_timely_snapshot_chunks_have_no_total_duration_limit() {
        let bytes = vec![42; 4 * 64 * 1024];
        let mut source = anonymous_document(&std::env::temp_dir()).unwrap();
        source.write_all(&bytes).unwrap();
        let base = std::time::Instant::now();
        let seconds = std::cell::Cell::new(0);
        let clock = || {
            let at = seconds.get();
            seconds.set(at + 1);
            base + std::time::Duration::from_secs(at)
        };
        let mut output = Vec::new();
        copy_document_chunks(
            &source,
            &mut output,
            bytes.len() as u64,
            &AtomicBool::new(false),
            &clock,
        )
        .unwrap();
        assert_eq!(output, bytes);
        assert!(seconds.get() > 5);
    }

    /// A sparse source: its length costs no disk, as a hostile one would.
    fn sparse_source(header: &[u8], length: u64) -> File {
        let mut source = anonymous_document(&std::env::temp_dir()).unwrap();
        source.write_all(header).unwrap();
        source.set_len(length).unwrap();
        source
    }

    fn refusing(errno: i32) -> impl Fn(&File, libc::off_t) -> io::Result<()> {
        move |_, _| Err(io::Error::from_raw_os_error(errno))
    }

    #[test]
    fn a_document_that_is_not_a_pdf_is_refused_before_space_is_reserved() {
        let never = |_: &File, _: libc::off_t| -> io::Result<()> {
            panic!("no space is reserved for a document that is not a PDF")
        };
        for source in [sparse_source(b"<html>", 1 << 30), sparse_source(b"%PD", 3)] {
            assert_eq!(
                snapshot_document_with(
                    &source,
                    &AtomicBool::new(false),
                    &std::env::temp_dir(),
                    &never
                )
                .unwrap_err(),
                Error::Unsupported
            );
        }
    }

    #[test]
    fn the_whole_copy_is_reserved_before_its_first_byte() {
        let length = 1u64 << 30;
        let source = sparse_source(b"%PDF-1.7", length);
        let reserved = std::cell::Cell::new(None);
        let full = |target: &File, asked: libc::off_t| -> io::Result<()> {
            reserved.set(Some((target.metadata().unwrap().len(), asked)));
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        };
        assert_eq!(
            snapshot_document_with(
                &source,
                &AtomicBool::new(false),
                &std::env::temp_dir(),
                &full
            )
            .unwrap_err(),
            Error::DocumentSpace
        );
        assert_eq!(
            reserved.get(),
            Some((0, length as libc::off_t)),
            "the empty copy asked for the document's whole length"
        );
        for (errno, expected) in [
            (libc::EDQUOT, Error::DocumentSpace),
            (libc::EIO, Error::DocumentStorage),
        ] {
            assert_eq!(
                snapshot_document_with(
                    &source,
                    &AtomicBool::new(false),
                    &std::env::temp_dir(),
                    &refusing(errno)
                )
                .unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn a_filesystem_that_cannot_reserve_space_still_takes_the_copy() {
        let document = b"%PDF-1.7 whole document";
        let source = sparse_source(document, document.len() as u64);
        let interrupted = std::cell::Cell::new(true);
        let once_interrupted = |_: &File, _: libc::off_t| -> io::Result<()> {
            if interrupted.replace(false) {
                Err(io::Error::from_raw_os_error(libc::EINTR))
            } else {
                Ok(())
            }
        };
        let unsupported = refusing(libc::EOPNOTSUPP);
        let absent = refusing(libc::ENOSYS);
        type Allocate<'a> = &'a dyn Fn(&File, libc::off_t) -> io::Result<()>;
        let routes: [Allocate<'_>; 4] = [&allocate, &once_interrupted, &unsupported, &absent];
        for allocate in routes {
            let snapshot = snapshot_document_with(
                &source,
                &AtomicBool::new(false),
                &std::env::temp_dir(),
                allocate,
            )
            .unwrap();
            let mut copied = vec![0; document.len()];
            assert_eq!(snapshot.len(), document.len() as u64);
            assert_eq!(snapshot.read_at(&mut copied, 0).unwrap(), document.len());
            assert_eq!(copied, document);
        }
        assert!(!interrupted.get(), "an interrupted reservation is retried");
    }

    #[test]
    fn a_full_disk_during_an_unreserved_copy_says_there_is_no_space() {
        let source = sparse_source(b"%PDF-1.7", 8);
        let stopped = std::time::Instant::now();
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(libc::ENOSPC))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            copy_document_chunks(&source, &mut Full, 8, &AtomicBool::new(false), &|| stopped),
            Err(Error::DocumentSpace)
        );
    }
}

#[cfg(test)]
mod presentation_tests;
