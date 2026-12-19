use super::*;
use crate::desktop_protocol::ClipboardPreservationFailureKind;
use smithay::reexports::wayland_server::backend::ObjectId;

#[derive(Debug)]
pub(super) struct ClipboardPreservationCause(pub(super) ClipboardPreservationFailureKind);
impl std::fmt::Display for ClipboardPreservationCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "clipboard preservation cause: {:?}", self.0)
    }
}
impl std::error::Error for ClipboardPreservationCause {}

pub(super) fn clipboard_preservation_failure_kind(
    error: &anyhow::Error,
) -> ClipboardPreservationFailureKind {
    error.downcast_ref::<ClipboardPreservationCause>().map_or(
        ClipboardPreservationFailureKind::SourceUnreadable,
        |cause| cause.0,
    )
}

fn clipboard_storage_error(error: io::Error) -> anyhow::Error {
    let kind = if error.kind() == io::ErrorKind::StorageFull
        || error.raw_os_error() == Some(libc::ENOSPC)
    {
        ClipboardPreservationFailureKind::StorageFull
    } else {
        ClipboardPreservationFailureKind::StorageUnavailable
    };
    anyhow::Error::new(error).context(ClipboardPreservationCause(kind))
}

/// Immutable source-independent bytes. File reads always run on a transfer worker;
/// positional reads give simultaneous pastes independent cursors.
#[derive(Clone, Debug)]
pub enum ClipboardPayload {
    Memory(Arc<Vec<u8>>, Option<Arc<ClipboardBudget>>),
    File(Arc<ClipboardFile>),
}
#[derive(Debug)]
pub struct ClipboardFile {
    file: File,
    length: u64,
    _budget: Arc<ClipboardBudget>,
}
impl ClipboardPayload {
    pub(super) fn kept_file(file: File, length: u64) -> Self {
        Self::File(Arc::new(ClipboardFile {
            file,
            length,
            _budget: Arc::new(ClipboardBudget::default()),
        }))
    }
}
impl From<Vec<u8>> for ClipboardPayload {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Memory(Arc::new(bytes), None)
    }
}
impl ClipboardPayload {
    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Memory(bytes, _) => bytes.len() as u64,
            Self::File(file) => file.length,
        }
    }
    pub(super) fn read_at(&self, offset: u64, into: &mut [u8]) -> io::Result<usize> {
        use std::os::unix::fs::FileExt;
        if offset >= self.len() {
            return Ok(0);
        }
        let take = usize::try_from((self.len() - offset).min(into.len() as u64))
            .expect("a chunk fits usize");
        match self {
            Self::Memory(bytes, _) => {
                let start = usize::try_from(offset).map_err(io::Error::other)?;
                into[..take].copy_from_slice(&bytes[start..start + take]);
                Ok(take)
            }
            Self::File(file) => {
                let read = file.file.read_at(&mut into[..take], offset)?;
                if read == 0 {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the preserved copy could not be read completely",
                    ))
                } else {
                    Ok(read)
                }
            }
        }
    }
    #[cfg(test)]
    pub(super) fn prefix(&self, bound: usize) -> io::Result<Vec<u8>> {
        let length =
            usize::try_from(self.len().min(bound as u64)).expect("bounded prefix fits memory");
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length).map_err(io::Error::other)?;
        bytes.resize(length, 0);
        let mut offset = 0;
        while offset < length {
            match self.read_at(offset as u64, &mut bytes[offset..]) {
                Ok(0) => break,
                Ok(read) => offset += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        bytes.truncate(offset);
        Ok(bytes)
    }
}

fn anonymous_clipboard_file(directory: &Path) -> io::Result<File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the private copy storage is not protected",
        ));
    }
    // The file is already unlinked and close-on-exec. Set its private mode
    // explicitly before any copied bytes are written.
    let file = tempfile::tempfile_in(directory)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

fn append_clipboard_file(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the live file and complete output slot are valid for fstatvfs.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), space.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful fstatvfs initialized the complete record.
    let space = unsafe { space.assume_init() };
    require_clipboard_space(space.f_bavail.saturating_mul(space.f_frsize), bytes.len())?;
    file.write_all(bytes)
}

fn require_clipboard_space(available: u64, length: usize) -> io::Result<()> {
    if available < length as u64 {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "There is not enough disk space to keep this copy.",
        ));
    }
    Ok(())
}

fn reserve_clipboard_memory(bytes: &mut Vec<u8>, additional: usize) -> Result<()> {
    bytes
        .try_reserve_exact(additional)
        .context("allocate memory for this copy")
        .context(ClipboardPreservationCause(
            ClipboardPreservationFailureKind::MemoryUnavailable,
        ))
}

#[derive(Default)]
pub(super) struct ClipboardCaptureWorkers {
    jobs: Vec<(Arc<seeddesk_wait::Flag>, seeddesk_wait::Thread<()>)>,
    backup: Option<ClipboardBackup>,
}
impl ClipboardCaptureWorkers {
    pub(super) fn backup_source(&self) -> Option<&SelectionSource> {
        self.backup.as_ref()?.source.as_ref()
    }

    fn cancel(&mut self) {
        if let Some(backup) = self.backup.take() {
            if backup.proxy {
                if let Some(source) = backup.source.filter(SelectionSource::is_alive) {
                    source.cancel();
                }
            }
        }
        for (cancel, _) in &self.jobs {
            cancel.raise();
        }
        self.jobs.retain(|(_, worker)| !worker.is_finished());
    }
}
impl Drop for ClipboardCaptureWorkers {
    fn drop(&mut self) {
        self.cancel();
        // The owning Wayland state is destroyed after the event loop has stopped.
        for (_, worker) in self.jobs.drain(..) {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Debug)]
pub enum ClipboardSelection {
    /// Broker-owned bytes per MIME type: serves as a live conversion proxy while natural forms
    /// forward to the source, then stays immutable after source death regardless of screen or app
    /// changes.
    Composed(Arc<BTreeMap<String, Arc<ClipboardPayload>>>),
    /// The selection a client of one X server took. The desktop's clipboard is
    /// the seat's, so the broker holds the Wayland side of it on that client's
    /// behalf and answers every paste by asking that server for the bytes.
    X11(XwmId, u64, u64),
}

/// Seat clipboard offer and owning X server, kept by the broker so every X server—including ones
/// started long after the copy—can be updated separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClipboardOffer {
    pub(super) mime_types: Vec<String>,
    pub(super) x11_owner: Option<XwmId>,
    pub(super) x11_epoch: Option<u64>,
}

/// KDE/KeePassXC convention: presence alone marks secret without reading bytes from the source.
pub(super) const PASSWORD_MANAGER_HINT: &str = "x-kde-passwordManagerHint";

pub(super) fn clipboard_marked_secret(offered: &[String]) -> bool {
    offered.iter().any(|mime| mime == PASSWORD_MANAGER_HINT)
}

/// Only capture safe compatibility formats; reading unknown formats can commit a deferred Cut or
/// trigger exporters.
pub(super) fn clipboard_backup_mime_types(offered: &[String]) -> Vec<String> {
    if clipboard_marked_secret(offered) {
        return Vec::new();
    }
    let mut selected = [
        "x-special/gnome-copied-files",
        "text/uri-list",
        "application/x-kde-cutselection",
        "image/svg+xml",
    ]
    .into_iter()
    .filter(|mime| offered.iter().any(|offered| offered == mime))
    .map(str::to_owned)
    .collect::<Vec<_>>();
    // Preserve one raster form, covering every source of the desktop's
    // existing picture-to-text conversion without running every exporter.
    if let Some(image) = ["image/png", "image/bmp", "image/jpeg"]
        .into_iter()
        .find(|mime| offered.iter().any(|offered| offered == mime))
    {
        selected.push(image.to_owned());
    }
    if let Some(text) = [
        "text/plain;charset=utf-8",
        "text/plain;charset=UTF-8",
        "UTF8_STRING",
        "text/plain",
    ]
    .into_iter()
    .find(|mime| offered.iter().any(|offered| offered == mime))
    {
        selected.push(text.to_owned());
    }
    selected
}

/// Automatic backup budgets, shared by captures, retained selections and old
/// selections still being pasted. These never limit a deliberate live Paste.
pub(super) const PRESERVED_CLIPBOARD_MEMORY_BYTES: usize = 64 * 1024 * 1024;
const PRESERVED_CLIPBOARD_SPOOL_BYTES: usize = 256 * 1024 * 1024;
const CLIPBOARD_BACKUP_LIFETIME: Duration = Duration::from_secs(30);
static CLIPBOARD_BACKUP_MEMORY: AtomicUsize = AtomicUsize::new(0);
static CLIPBOARD_BACKUP_SPOOL: AtomicUsize = AtomicUsize::new(0);

/// Accounting is retained by every payload until its last paste reader ends.
#[derive(Debug, Default)]
pub struct ClipboardBudget {
    memory: usize,
    spool: usize,
}
fn claim_clipboard_bytes(counter: &AtomicUsize, bytes: usize, limit: usize) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
            used.checked_add(bytes).filter(|total| *total <= limit)
        })
        .is_ok()
}
impl ClipboardBudget {
    fn memory(&mut self, bytes: usize) -> bool {
        if !claim_clipboard_bytes(
            &CLIPBOARD_BACKUP_MEMORY,
            bytes,
            PRESERVED_CLIPBOARD_MEMORY_BYTES,
        ) {
            return false;
        }
        self.memory += bytes;
        true
    }
    fn release_memory(&mut self, bytes: usize) {
        self.memory -= bytes;
        CLIPBOARD_BACKUP_MEMORY.fetch_sub(bytes, Ordering::SeqCst);
    }
    fn spool(&mut self, bytes: usize) -> Result<()> {
        ensure!(
            claim_clipboard_bytes(
                &CLIPBOARD_BACKUP_SPOOL,
                bytes,
                PRESERVED_CLIPBOARD_SPOOL_BYTES
            ),
            anyhow!("automatic clipboard backup storage is already in use").context(
                ClipboardPreservationCause(ClipboardPreservationFailureKind::StorageFull)
            )
        );
        self.spool += bytes;
        Ok(())
    }
}
impl Drop for ClipboardBudget {
    fn drop(&mut self) {
        CLIPBOARD_BACKUP_MEMORY.fetch_sub(self.memory, Ordering::SeqCst);
        CLIPBOARD_BACKUP_SPOOL.fetch_sub(self.spool, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct ClipboardBackup {
    /// The client source being preserved: a data device's or a data-control
    /// device's, which are the same clipboard.
    source: Option<SelectionSource>,
    gone: bool,
    captured: Option<Arc<BTreeMap<String, Arc<ClipboardPayload>>>>,
    natural: Vec<String>,
    retained: Vec<String>,
    x11_owner: Option<XwmId>,
    x11_epoch: Option<u64>,
    proxy: bool,
}

/// Process-wide limit on concurrent clipboard materializations; superseded captures still waiting
/// on unresponsive owners continue to occupy slots.
const MAX_CLIPBOARD_CAPTURES: usize = 4;
static CLIPBOARD_CAPTURES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn clipboard_captures_in_flight() -> usize {
    CLIPBOARD_CAPTURES.load(Ordering::SeqCst)
}

pub(super) struct ClipboardCaptureSlot;

impl ClipboardCaptureSlot {
    fn claim() -> Option<Self> {
        if CLIPBOARD_CAPTURES.fetch_add(1, Ordering::SeqCst) >= MAX_CLIPBOARD_CAPTURES {
            CLIPBOARD_CAPTURES.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for ClipboardCaptureSlot {
    fn drop(&mut self) {
        CLIPBOARD_CAPTURES.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) struct FinishedClipboardCapture {
    pub(super) revision: u64,
    pub(super) intent: u64,
    pub(super) result: Result<Vec<(String, ClipboardPayload)>>,
}

pub(super) struct PreparedClipboardTransfer {
    pub(super) mime_type: String,
    pub(super) reader: OwnedFd,
    pub(super) writer: OwnedFd,
}

pub(super) fn prepare_clipboard_capture(
    mime_types: &[String],
) -> Result<(ClipboardCaptureSlot, Vec<PreparedClipboardTransfer>)> {
    if mime_types.is_empty() {
        return Err(
            anyhow!("a clipboard with no media types cannot be preserved").context(
                ClipboardPreservationCause(ClipboardPreservationFailureKind::SourceUnreadable),
            ),
        );
    }
    let mime_types = clipboard_backup_mime_types(mime_types);
    let slot = ClipboardCaptureSlot::claim()
        .context("the maximum number of client clipboard selections are already being preserved")
        .context(ClipboardPreservationCause(
            ClipboardPreservationFailureKind::Busy,
        ))?;
    let mut transfers = Vec::with_capacity(mime_types.len());
    for mime_type in &mime_types {
        let (reader, writer) = clipboard_pipe().context(ClipboardPreservationCause(
            ClipboardPreservationFailureKind::Busy,
        ))?;
        transfers.push(PreparedClipboardTransfer {
            mime_type: mime_type.clone(),
            reader,
            writer,
        });
    }
    Ok((slot, transfers))
}

/// Concurrently polls all requested writer pipes on one worker so a large representation cannot
/// block others, requiring EOF on every pipe (never advertising partial captures). `deadline` on
/// [`CLIPBOARD_CAPTURE`] was taken at request time and resets only on actual byte progress.
pub(super) fn read_clipboard_transfers(
    transfers: Vec<(String, OwnedFd)>,
    memory_threshold: usize,
    deadline: Instant,
    cancel: &seeddesk_wait::Flag,
    directory: &Path,
) -> Result<Vec<(String, ClipboardPayload)>> {
    read_clipboard_transfers_using(transfers, memory_threshold, deadline, cancel, || {
        anonymous_clipboard_file(directory)
    })
}
struct ClipboardCaptureProgress {
    deadline: Instant,
    expires: Instant,
}
impl ClipboardCaptureProgress {
    fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            expires: CLIPBOARD_CAPTURE.deadline(CLIPBOARD_BACKUP_LIFETIME),
        }
    }
    fn received(&mut self, bytes: usize) {
        if bytes != 0 {
            self.deadline = CLIPBOARD_CAPTURE
                .deadline(CLIPBOARD_READ_TIMEOUT)
                .min(self.expires);
        }
    }
}
fn read_clipboard_transfers_using(
    transfers: Vec<(String, OwnedFd)>,
    memory_threshold: usize,
    deadline: Instant,
    cancel: &seeddesk_wait::Flag,
    mut create: impl FnMut() -> io::Result<File>,
) -> Result<Vec<(String, ClipboardPayload)>> {
    struct Transfer {
        mime_type: String,
        reader: File,
        bytes: Vec<u8>,
        file: Option<File>,
        length: u64,
        complete: bool,
    }
    ensure!(
        !transfers.is_empty(),
        "a clipboard capture has no transfers"
    );
    let mut budget = ClipboardBudget::default();
    let mut transfers = transfers
        .into_iter()
        .map(|(mime_type, reader)| Transfer {
            mime_type,
            reader: File::from(reader),
            bytes: Vec::new(),
            file: None,
            length: 0,
            complete: false,
        })
        .collect::<Vec<_>>();
    let mut progress = ClipboardCaptureProgress::new(deadline);
    let mut spilled = false;
    let mut chunk = [0; 8192];
    while transfers.iter().any(|transfer| !transfer.complete) {
        ensure!(!cancel.is_raised(), "clipboard preservation was superseded");
        ensure!(
            !CLIPBOARD_CAPTURE.remaining(progress.expires).is_zero(),
            anyhow!("automatic clipboard backup did not finish within its lifetime").context(
                ClipboardPreservationCause(ClipboardPreservationFailureKind::SourceStopped)
            )
        );
        let waiting = transfers
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (!t.complete).then_some(i))
            .collect::<Vec<_>>();
        let mut watched = waiting
            .iter()
            .map(|i| {
                (
                    transfers[*i].reader.as_fd(),
                    seeddesk_wait::Interest::Readable,
                )
            })
            .collect::<Vec<_>>();
        watched.push((cancel.as_fd(), seeddesk_wait::Interest::Readable));
        let ready = seeddesk_wait::first_ready(
            &watched,
            &CLIPBOARD_CAPTURE.until(progress.deadline.min(progress.expires)),
        )
        .context("wait for the bytes behind a copy")?;
        drop(watched);
        let ready = ready
            .context("the selection's owner stopped making progress while its copy was being kept")
            .context(ClipboardPreservationCause(
                ClipboardPreservationFailureKind::SourceStopped,
            ))?;
        ensure!(
            ready < waiting.len() && !cancel.is_raised(),
            "clipboard preservation was superseded"
        );
        let index = waiting[ready];
        let read = match transfers[index].reader.read(&mut chunk) {
            Ok(0) => {
                transfers[index].complete = true;
                continue;
            }
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error).context("read a copy completely"),
        };
        // Only actual bytes reset the existing two-second stalled-source watchdog.
        progress.received(read);
        let capacity = transfers[index].bytes.capacity();
        let needed = transfers[index].bytes.len() + read;
        let desired = if needed <= capacity {
            capacity
        } else {
            needed
                .max(capacity.saturating_mul(2))
                .min(memory_threshold.saturating_sub(budget.memory - capacity))
        };
        let growth = desired.saturating_sub(capacity);
        // Account allocated capacity, including unused Vec reserve, before
        // asking the allocator. Contended RAM falls back to bounded spool.
        if !spilled && (desired < needed || !budget.memory(growth)) {
            for transfer in &mut transfers {
                budget.spool(transfer.bytes.len())?;
                let mut file = create()
                    .map_err(clipboard_storage_error)
                    .context("open private storage for this copy")?;
                append_clipboard_file(&mut file, &transfer.bytes)
                    .map_err(clipboard_storage_error)
                    .context("keep this copy in private storage")?;
                let capacity = transfer.bytes.capacity();
                transfer.bytes = Vec::new();
                budget.release_memory(capacity);
                transfer.file = Some(file);
            }
            spilled = true;
        } else if !spilled && growth != 0 {
            reserve_clipboard_memory(&mut transfers[index].bytes, desired - (needed - read))?;
            let actual = transfers[index].bytes.capacity();
            // try_reserve_exact does not promise exact capacity on every
            // allocator. Refuse any unaccountable reserve rather than retain it.
            if actual < desired {
                budget.release_memory(desired - actual);
            }
            ensure!(
                actual <= desired || budget.memory(actual - desired),
                anyhow!("automatic clipboard backup memory is already in use").context(
                    ClipboardPreservationCause(ClipboardPreservationFailureKind::MemoryUnavailable)
                )
            );
        }
        let transfer = &mut transfers[index];
        transfer.length = transfer
            .length
            .checked_add(read as u64)
            .context("the copy's size cannot be represented on this machine")?;
        if let Some(file) = transfer.file.as_mut() {
            budget.spool(read)?;
            append_clipboard_file(file, &chunk[..read])
                .map_err(clipboard_storage_error)
                .context("keep this copy in private storage")?;
        } else {
            transfer.bytes.extend_from_slice(&chunk[..read]);
        }
    }
    let budget = Arc::new(budget);
    Ok(transfers
        .into_iter()
        .map(|t| {
            (
                t.mime_type,
                match t.file {
                    Some(file) => ClipboardPayload::File(Arc::new(ClipboardFile {
                        file,
                        length: t.length,
                        _budget: budget.clone(),
                    })),
                    None => ClipboardPayload::Memory(Arc::new(t.bytes), Some(budget.clone())),
                },
            )
        })
        .collect())
}

/// Max concurrent broker-owned paste writers; bounded because each occupies a thread until its
/// reader finishes, aborts, or hits the idle deadline.
pub(super) const MAX_CLIPBOARD_WRITERS: usize = 16;
static CLIPBOARD_WRITERS: AtomicUsize = AtomicUsize::new(0);
/// How long any paste destination may stop accepting bytes, including
/// already-nonblocking Xwayland pipes. Actual writes refresh this idle timeout;
/// steady progress never imposes a total size or transfer-time limit.
pub(super) const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const CLIPBOARD_WRITE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.clipboard_write");

/// One paste worker, returned even if setting up or spawning its writer fails.
pub(super) struct ClipboardWriterSlot;

impl ClipboardWriterSlot {
    pub(super) fn claim() -> Option<Self> {
        if CLIPBOARD_WRITERS.fetch_add(1, Ordering::SeqCst) >= MAX_CLIPBOARD_WRITERS {
            CLIPBOARD_WRITERS.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for ClipboardWriterSlot {
    fn drop(&mut self) {
        CLIPBOARD_WRITERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Makes every client destination nonblocking before its first write. All
/// destinations use the same progress-based idle timeout, whatever their flags.
pub(super) fn prepare_clipboard_writer(destination: &File) -> io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(destination)?;
    if !flags.contains(rustix::fs::OFlags::NONBLOCK) {
        rustix::fs::fcntl_setfl(destination, flags | rustix::fs::OFlags::NONBLOCK)?;
    }
    Ok(())
}

pub(super) fn write_clipboard_payload(
    slot: ClipboardWriterSlot,
    _mime: &str,
    payload: &ClipboardPayload,
    fd: OwnedFd,
) -> io::Result<()> {
    let _slot = slot;
    let mut destination = File::from(fd);
    prepare_clipboard_writer(&destination)?;
    let mut offset = 0u64;
    let mut chunk = [0; 8192];
    while offset < payload.len() {
        let read = match payload.read_at(offset, &mut chunk) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the preserved copy ended early",
            ));
        }
        write_clipboard_transfer(&mut destination, &chunk[..read], CLIPBOARD_WRITE_TIMEOUT)?;
        offset = offset
            .checked_add(read as u64)
            .ok_or_else(|| io::Error::other("copy size overflow"))?;
    }
    Ok(())
}

/// Smithay's X11 bridge pipe is O_NONBLOCK, so write_all would fail at 64 KiB instead of polling
/// for incremental reads.
pub(super) fn write_clipboard_transfer(
    destination: &mut (impl Write + AsFd),
    mut bytes: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    let mut deadline = CLIPBOARD_WRITE.deadline(timeout);
    while !bytes.is_empty() {
        match destination.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "clipboard destination accepted no bytes",
                ));
            }
            Ok(written) => {
                bytes = &bytes[written..];
                deadline = CLIPBOARD_WRITE.deadline(timeout);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let remaining = CLIPBOARD_WRITE.remaining(deadline);
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "clipboard destination stayed full",
                    ));
                }
                let watched = [(destination.as_fd(), seeddesk_wait::Interest::Writable)];
                let Some((_, ready)) =
                    seeddesk_wait::first_readiness(&watched, &CLIPBOARD_WRITE.until(deadline))?
                else {
                    continue;
                };
                if ready.ended() {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "clipboard destination closed",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Writes broker-held bytes to a pasting client; both original captured representations and
/// declared conversion outputs converge here identically.
pub(super) fn serve_clipboard_bytes(mime_type: String, bytes: Arc<Vec<u8>>, fd: OwnedFd) {
    serve_clipboard_payload(
        mime_type,
        Arc::new(ClipboardPayload::Memory(bytes, None)),
        fd,
    );
}
pub(super) fn serve_clipboard_payload(
    mime_type: String,
    bytes: Arc<ClipboardPayload>,
    fd: OwnedFd,
) {
    let Some(slot) = ClipboardWriterSlot::claim() else {
        warn!(
            event = "clipboard_paste_refused",
            %mime_type,
            limit = MAX_CLIPBOARD_WRITERS,
            "too many pastes of this selection are still being read"
        );
        return;
    };
    // A copied picture can be far larger than a pipe buffer and the pasting
    // client reads it at its own pace, so this write can never happen on the
    // thread that owns the compositor's event loop.
    let writer = seeddesk_wait::spawn(
        thread::Builder::new().name("seeddesk-clipboard".to_owned()),
        move || {
            let result = write_clipboard_payload(slot, &mime_type, &bytes, fd);
            match result {
                Ok(()) => info!(
                    event = "clipboard_paste_served",
                    %mime_type,
                    bytes = bytes.len()
                ),
                // A reader that stops early is an ordinary paste the user
                // abandoned, not a broker failure.
                Err(error) => debug!(event = "clipboard_paste_unfinished", %mime_type, %error),
            }
        },
    );
    if let Err(error) = writer {
        error!(event = "clipboard_paste_thread_failed", %error);
    }
}

/// Process-wide limit on concurrent conversion subprocesses; prevents multiple apps or slow
/// converters from spawning one process per paste request.
pub(super) const MAX_CLIPBOARD_CONVERSION_WORKERS: usize = 2;
static CLIPBOARD_CONVERSION_WORKERS: AtomicUsize = AtomicUsize::new(0);
/// How many pastes may be waiting for a derived type at once. Each holds the
/// descriptor a client is reading, so the queue is bounded exactly as the
/// writers are.
pub(super) const MAX_WAITING_CLIPBOARD_CONVERSIONS: usize = 16;
static WAITING_CLIPBOARD_PASTES: AtomicUsize = AtomicUsize::new(0);

/// One waiting paste, counted across pending queues and running conversions.
pub(super) struct WaitingClipboardPasteSlot;

impl WaitingClipboardPasteSlot {
    pub(super) fn claim() -> Option<Self> {
        if WAITING_CLIPBOARD_PASTES.fetch_add(1, Ordering::SeqCst)
            >= MAX_WAITING_CLIPBOARD_CONVERSIONS
        {
            WAITING_CLIPBOARD_PASTES.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for WaitingClipboardPasteSlot {
    fn drop(&mut self) {
        WAITING_CLIPBOARD_PASTES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One of the [`MAX_CLIPBOARD_CONVERSION_WORKERS`] slots a running conversion
/// occupies. The count goes back down when this is dropped, so a conversion
/// that never reaches its thread costs the desktop nothing.
pub(super) struct ClipboardConversionSlot;

impl ClipboardConversionSlot {
    pub(super) fn claim() -> Option<Self> {
        if CLIPBOARD_CONVERSION_WORKERS.fetch_add(1, Ordering::SeqCst)
            >= MAX_CLIPBOARD_CONVERSION_WORKERS
        {
            CLIPBOARD_CONVERSION_WORKERS.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for ClipboardConversionSlot {
    fn drop(&mut self) {
        CLIPBOARD_CONVERSION_WORKERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Cached conversion outputs for the current selection, bundling `revision` with `produced` in one
/// struct so outputs and selection identity cannot disagree.
#[derive(Debug, Default)]
pub(super) struct DerivedClipboard {
    revision: u64,
    produced: BTreeMap<String, Arc<Vec<u8>>>,
}

impl DerivedClipboard {
    pub(super) fn invalidate(&mut self, revision: u64) {
        self.revision = revision;
        self.produced.clear();
    }

    /// Stores conversion outputs under all target MIME types, rejecting results whose `revision` is
    /// stale so an old copy is never advertised as current; returns whether kept.
    pub(super) fn retain(
        &mut self,
        revision: u64,
        targets: &[String],
        produced: &Arc<Vec<u8>>,
    ) -> bool {
        if revision != self.revision {
            return false;
        }
        for target in targets {
            self.produced.insert(target.clone(), Arc::clone(produced));
        }
        true
    }

    pub(super) fn get(&self, mime_type: &str) -> Option<Arc<Vec<u8>>> {
        self.produced.get(mime_type).cloned()
    }
}

/// Retains only successful conversions (including empty output, e.g. an image with no text);
/// failures drop waiting fds so clients see immediate EOF rather than hanging or receiving partial
/// output.
#[must_use]
pub(super) const fn clipboard_conversion_retained(outcome: ClipboardConversionOutcome) -> bool {
    matches!(
        outcome,
        ClipboardConversionOutcome::Converted | ClipboardConversionOutcome::Empty
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OwnedClipboardAnswer {
    Held,
    Derived,
    Convert,
    Unoffered,
}

/// Decides how to answer a paste before moving any fd, enforcing lazy per-selection priority:
/// original copy wins over cached conversion, which wins over spawning a new converter.
#[must_use]
pub(super) fn owned_clipboard_answer(
    contents: &BTreeMap<String, Arc<ClipboardPayload>>,
    derived: &DerivedClipboard,
    conversions: &[ClipboardConversion],
    mime_type: &str,
) -> OwnedClipboardAnswer {
    if contents.contains_key(mime_type) {
        return OwnedClipboardAnswer::Held;
    }
    if derived.get(mime_type).is_some() {
        return OwnedClipboardAnswer::Derived;
    }
    let offered = contents.keys().cloned().collect::<Vec<_>>();
    if clipboard_conversion_for(conversions, &offered, mime_type).is_some() {
        return OwnedClipboardAnswer::Convert;
    }
    OwnedClipboardAnswer::Unoffered
}

/// Open paste pipe held while conversion runs: keeping `fd` open makes the pasting app wait, and
/// dropping it on failure signals EOF (empty selection) which every app handles.
pub(super) struct WaitingClipboardPaste {
    pub(super) mime_type: String,
    pub(super) fd: OwnedFd,
    pub(super) _slot: WaitingClipboardPasteSlot,
}

/// Queued conversion request deferred from Wayland dispatch (which holds the seat without registry
/// or launcher access) to the next event-loop turn.
pub(super) struct PendingClipboardConversion {
    pub(super) revision: u64,
    pub(super) waiting: WaitingClipboardPaste,
}

pub(super) struct RunningClipboardConversion {
    /// The selection it is reading. A result carrying an older identity is
    /// never advertised as a representation of the copy standing now.
    pub(super) revision: u64,
    /// Every media type this one run answers, which is what lets a second
    /// paste asking for another spelling of the same thing wait for it
    /// instead of starting a second program.
    pub(super) targets: Vec<String>,
    pub(super) waiting: Vec<WaitingClipboardPaste>,
    pub(super) cancel: Arc<seeddesk_wait::Flag>,
    pub(super) worker: Option<seeddesk_wait::Thread<()>>,
}

pub(super) struct FinishedClipboardConversion {
    pub(super) revision: u64,
    pub(super) targets: Vec<String>,
    pub(super) outcome: ClipboardConversionOutcome,
    pub(super) produced: Vec<u8>,
}

/// Conversion child before its worker thread takes ownership; `Drop` kills its process group and
/// removes its runtime dir if thread spawn fails.
pub(super) struct PendingClipboardConversionProcess {
    pub(super) child: Option<crate::spawner::LaunchChild>,
    pub(super) input: Option<ChildStdin>,
    pub(super) output: Option<ChildStdout>,
    pub(super) socket_guard: Option<ApplicationSocketGuard>,
    pub(super) runtime_directory: Option<PathBuf>,
}

impl Drop for PendingClipboardConversionProcess {
    fn drop(&mut self) {
        self.input = None;
        self.output = None;
        if let Some(child) = self.child.take() {
            terminate_child_process_group(child, "unstarted clipboard conversion");
        }
        self.socket_guard = None;
        if let Some(runtime_directory) = self.runtime_directory.take() {
            remove_application_runtime_directory(&runtime_directory);
        }
    }
}

/// Feeds input and drains output concurrently by polling both pipes; sequential I/O would deadlock
/// if the payload exceeds pipe capacity or the converter writes before reading EOF.
pub(super) fn exchange_clipboard_conversion(
    input: ChildStdin,
    mut output: ChildStdout,
    source: &ClipboardPayload,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>> {
    set_nonblocking(input.as_raw_fd()).context("make a clipboard converter's input nonblocking")?;
    set_nonblocking(output.as_raw_fd())
        .context("make a clipboard converter's output nonblocking")?;
    // Dropping this is what tells the converter its input has ended, so it is
    // held only while there is still something to hand over.
    let mut input = Some(input);
    let mut written = 0u64;
    let mut produced = Vec::new();
    let mut chunk = [0u8; 8192];
    while input.is_some() {
        let remaining = CLIPBOARD_CONVERSION.remaining(deadline);
        if remaining.is_zero() {
            bail!("the converter had not finished within the time it was given");
        }
        let mut waited = [
            libc::pollfd {
                fd: output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: input.as_ref().map_or(-1, std::os::fd::AsRawFd::as_raw_fd),
                events: libc::POLLOUT,
                revents: 0,
            },
        ];
        let wait_millis =
            i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        // SAFETY: `waited` stays allocated for this call and names only
        // descriptors owned by `input` and `output` for its whole duration.
        let ready = unsafe { libc::poll(waited.as_mut_ptr(), 2, wait_millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait on a clipboard converter");
        }
        if ready == 0 {
            // The wait only ends early; the watchdog above decides.
            continue;
        }
        if waited[0].revents != 0 {
            match read_clipboard_conversion_chunk(&mut output, &mut produced, limit, &mut chunk)? {
                // The converter closed its output before it had read
                // everything, which is a filter deciding it has enough.
                ClipboardConversionRead::Ended => return Ok(produced),
                ClipboardConversionRead::More => {}
            }
        }
        if waited[1].revents != 0 {
            let Some(writing) = input.as_mut() else {
                continue;
            };
            let mut source_chunk = [0; 8192];
            let read = source
                .read_at(written, &mut source_chunk)
                .context("read the copy for its conversion")?;
            match writing.write(&source_chunk[..read]) {
                Ok(0) => input = None,
                Ok(wrote) => written += wrote as u64,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                // Filter closing stdin early is not an error; stdout and exit status still decide
                // the outcome.
                Err(_) => input = None,
            }
            if written >= source.len() {
                input = None;
            }
        }
    }
    read_clipboard_conversion_output(&mut output, &mut produced, limit, deadline)?;
    Ok(produced)
}

enum ClipboardConversionRead {
    More,
    Ended,
}

/// Read up to limit + 1 bytes to distinguish exact-limit output from overflow without retaining
/// excess.
fn read_clipboard_conversion_chunk(
    output: &mut ChildStdout,
    produced: &mut Vec<u8>,
    limit: usize,
    chunk: &mut [u8; 8192],
) -> Result<ClipboardConversionRead> {
    let take = chunk.len().min(limit.saturating_sub(produced.len()) + 1);
    match output.read(&mut chunk[..take]) {
        Ok(0) => Ok(ClipboardConversionRead::Ended),
        Ok(read) => {
            produced.extend_from_slice(&chunk[..read]);
            if produced.len() > limit {
                bail!("the converter wrote more than the {limit} bytes it was allowed");
            }
            Ok(ClipboardConversionRead::More)
        }
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
            Ok(ClipboardConversionRead::More)
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Ok(ClipboardConversionRead::More)
        }
        Err(error) => Err(error).context("read what a clipboard converter wrote"),
    }
}

fn read_clipboard_conversion_output(
    output: &mut ChildStdout,
    produced: &mut Vec<u8>,
    limit: usize,
    deadline: Instant,
) -> Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        let remaining = CLIPBOARD_CONVERSION.remaining(deadline);
        if remaining.is_zero() {
            bail!("the converter had not finished within the time it was given");
        }
        let mut waited = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let wait_millis =
            i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        // SAFETY: one initialized pollfd names the descriptor `output` owns
        // for the whole of this call.
        let ready = unsafe { libc::poll(&raw mut waited, 1, wait_millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait on a clipboard converter");
        }
        if ready == 0 {
            // The wait only ends early; the watchdog above decides.
            continue;
        }
        if matches!(
            read_clipboard_conversion_chunk(output, produced, limit, &mut chunk)?,
            ClipboardConversionRead::Ended
        ) {
            return Ok(());
        }
    }
}

pub(super) struct ClipboardConversionRun {
    pub(super) revision: u64,
    pub(super) targets: Vec<String>,
    pub(super) process: PendingClipboardConversionProcess,
    pub(super) source: Arc<ClipboardPayload>,
    pub(super) timeout: Duration,
    pub(super) limit: usize,
}

pub(super) fn run_clipboard_conversion(
    run: ClipboardConversionRun,
    cancel: &seeddesk_wait::Flag,
    finished: &channel::Sender<FinishedClipboardConversion>,
) {
    let ClipboardConversionRun {
        revision,
        targets,
        process: mut pending,
        source,
        timeout,
        limit,
    } = run;
    let mut child = pending
        .child
        .take()
        .expect("a pending conversion owns its child");
    let input = pending
        .input
        .take()
        .expect("a pending conversion owns its input");
    let output = pending
        .output
        .take()
        .expect("a pending conversion owns its output");
    let socket_guard = pending
        .socket_guard
        .take()
        .expect("a pending conversion owns its socket guard");
    let runtime_directory = pending
        .runtime_directory
        .take()
        .expect("a pending conversion owns its runtime directory");
    let deadline = CLIPBOARD_CONVERSION.deadline(timeout);
    let exchanged = exchange_clipboard_conversion(input, output, &source, limit, deadline);
    let (outcome, produced) = match exchanged {
        Ok(produced) => {
            match wait_for_clipboard_conversion(&mut child, deadline, cancel) {
                BackgroundJobOutcome::Completed if produced.is_empty() => {
                    (ClipboardConversionOutcome::Empty, produced)
                }
                BackgroundJobOutcome::Completed => {
                    (ClipboardConversionOutcome::Converted, produced)
                }
                // A converter that wrote something and then failed is not one
                // this desktop may quote: half an answer read as a whole one
                // is worse than no answer.
                BackgroundJobOutcome::Failed => (ClipboardConversionOutcome::Failed, Vec::new()),
                BackgroundJobOutcome::TimedOut => {
                    (ClipboardConversionOutcome::TimedOut, Vec::new())
                }
            }
        }
        Err(error) => {
            let timed_out = CLIPBOARD_CONVERSION.expired(deadline);
            warn!(
                event = "clipboard_conversion_unfinished",
                error = %format_args!("{error:#}"),
                timed_out
            );
            kill_child_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            let outcome = if timed_out {
                ClipboardConversionOutcome::TimedOut
            } else {
                ClipboardConversionOutcome::Failed
            };
            (outcome, Vec::new())
        }
    };
    drop(socket_guard);
    remove_application_runtime_directory(&runtime_directory);
    if finished
        .send(FinishedClipboardConversion {
            revision,
            targets,
            outcome,
            produced,
        })
        .is_err()
    {
        warn!(
            event = "clipboard_conversion_undeliverable",
            "the session ended before this conversion could report itself"
        );
    }
}

/// Waits for one converter to exit, inside the time the whole conversion was
/// given rather than a deadline of its own.
pub(super) fn wait_for_clipboard_conversion(
    child: &mut impl crate::spawner::ManagedChild,
    deadline: Instant,
    cancel: &seeddesk_wait::Flag,
) -> BackgroundJobOutcome {
    let process_group = child.id();
    let bound = CLIPBOARD_CONVERSION.until(deadline);
    let exited = match crate::spawner::ManagedChild::pidfd(child) {
        Ok(exited) => exited,
        Err(_) => {
            kill_child_process_group(process_group);
            let _ = child.kill();
            let _ = child.wait();
            return BackgroundJobOutcome::Failed;
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                kill_child_process_group(process_group);
                return if status.success() {
                    BackgroundJobOutcome::Completed
                } else {
                    BackgroundJobOutcome::Failed
                };
            }
            Ok(None) if cancel.is_raised() => {
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return BackgroundJobOutcome::Failed;
            }
            Ok(None) if seeddesk_wait::Bound::remaining(&bound).is_none() => {
                kill_child_process_group(process_group);
                let _ = child.kill();
                let _ = child.wait();
                return BackgroundJobOutcome::TimedOut;
            }
            Ok(None) => {
                if seeddesk_wait::first_ready(
                    &[
                        (exited.as_fd(), seeddesk_wait::Interest::Readable),
                        (cancel.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &bound,
                )
                .is_err()
                {
                    kill_child_process_group(process_group);
                    let _ = child.kill();
                    let _ = child.wait();
                    return BackgroundJobOutcome::Failed;
                }
            }
            Err(_) => {
                kill_child_process_group(process_group);
                return BackgroundJobOutcome::Failed;
            }
        }
    }
}

/// Max concurrent seat clipboard reader threads; bounds thread creation if a caller re-queries
/// before prior owners respond.
pub(super) const MAX_CLIPBOARD_READERS: usize = 4;
static CLIPBOARD_READERS: AtomicUsize = AtomicUsize::new(0);
/// Max wait for a selection owner to write before reporting empty, preventing an unresponsive
/// source from permanently stalling the waiting UI or shell.
pub(super) const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const CLIPBOARD_READ: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.clipboard_read");
pub(super) const CLIPBOARD_CAPTURE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.clipboard_capture");
pub(super) const CLIPBOARD_CONVERSION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.clipboard_conversion");
const CLIPBOARD_CONVERSION_STOP: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.clipboard_conversion_stop");

/// RAII slot for [`MAX_CLIPBOARD_READERS`]; `Drop` releases the slot so failed pipe creation, owner
/// refusal, or thread-spawn failure never leaks capacity.
pub(super) struct ClipboardReadSlot;

impl ClipboardReadSlot {
    pub(super) fn claim() -> Option<Self> {
        if CLIPBOARD_READERS.fetch_add(1, Ordering::SeqCst) >= MAX_CLIPBOARD_READERS {
            CLIPBOARD_READERS.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for ClipboardReadSlot {
    fn drop(&mut self) {
        CLIPBOARD_READERS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) fn clipboard_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: `ends` is exactly the two-element array pipe2 fills, and neither
    // end is read out of it until the call is known to have succeeded.
    let created = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) };
    if created != 0 {
        return Err(io::Error::last_os_error()).context("open a pipe for a clipboard read");
    }
    // SAFETY: pipe2 succeeded, so both are fresh descriptors this process owns
    // and nothing else holds.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

/// Reads a selection pipe off the compositor thread using `poll` and a byte limit rather than
/// blocking `read`, so stalling, slow, or oversized peers end at the deadline or limit.
pub(super) fn read_clipboard_transfer(reader: OwnedFd, limit: usize) -> Result<Vec<u8>> {
    let deadline = CLIPBOARD_READ.deadline(CLIPBOARD_READ_TIMEOUT);
    // Whether the last wait ended with nothing to read, which names why the
    // watchdog ran out.
    let mut silent = false;
    let raw = reader.as_raw_fd();
    let mut pipe = File::from(reader);
    let mut bytes = seeddesk_core::authentication::PrivateBytes(Vec::new());
    bytes
        .try_reserve_exact(limit)
        .context("reserve the bounded clipboard read")?;
    let mut chunk = ClipboardReadChunk([0u8; 8192]);
    while bytes.len() < limit {
        let remaining = CLIPBOARD_READ.remaining(deadline);
        if remaining.is_zero() {
            if silent {
                bail!(
                    "the selection's owner wrote nothing for {} seconds",
                    CLIPBOARD_READ_TIMEOUT.as_secs()
                );
            }
            bail!(
                "the selection's owner had not finished writing it after {} seconds",
                CLIPBOARD_READ_TIMEOUT.as_secs()
            );
        }
        let mut waited = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // `poll` accepts only whole milliseconds. Rounding the remaining time
        // down would let it report a timeout just before `deadline`.
        let wait_millis =
            i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        // SAFETY: one initialized `pollfd` is described, and the descriptor in
        // it is owned by `pipe` for the whole of this call.
        let ready = unsafe { libc::poll(&mut waited, 1, wait_millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait for the bytes behind a selection");
        }
        // The wait only ends early; the watchdog above decides.
        silent = ready == 0;
        if silent {
            continue;
        }
        let taken = chunk.0.len().min(limit - bytes.len());
        match pipe.read(&mut chunk.0[..taken]) {
            Ok(0) => break,
            Ok(read) => bytes.extend_from_slice(&chunk.0[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("read the bytes behind a selection"),
        }
    }
    Ok(std::mem::take(&mut bytes.0))
}

#[cfg(test)]
pub(super) fn clipboard_text_of(bytes: &[u8]) -> Result<String> {
    clipboard_owned_text_of(bytes.to_vec())
}

/// Consume the read allocation, retaining only complete UTF-8 characters.
/// Failure and discarded trailing bytes are wiped before their owner drops.
pub(super) fn clipboard_owned_text_of(bytes: Vec<u8>) -> Result<String> {
    let mut bytes = seeddesk_core::authentication::PrivateBytes(bytes);
    match std::str::from_utf8(&bytes) {
        Ok(_) => {}
        Err(error) if error.error_len().is_none() => {
            let valid = error.valid_up_to();
            seeddesk_core::authentication::zero_bytes(&mut bytes[valid..]);
            bytes.truncate(valid);
        }
        Err(error) => return Err(error).context("the selection is not the text it was offered as"),
    }
    String::from_utf8(std::mem::take(&mut bytes.0)).map_err(|error| {
        let _invalid = seeddesk_core::authentication::PrivateBytes(error.into_bytes());
        anyhow::anyhow!("the selection is not the text it was offered as")
    })
}

struct ClipboardReadChunk([u8; 8192]);
impl Drop for ClipboardReadChunk {
    fn drop(&mut self) {
        seeddesk_core::authentication::zero_bytes(&mut self.0);
    }
}

/// Deduplicates offered MIME types in order; X11 targets (e.g. `UTF8_STRING` and
/// `text/plain;charset=utf-8`) can repeat the same type, and client lists are deduplicated on the
/// main event loop in O(N) time.
pub(super) fn distinct_mime_types(mime_types: Vec<String>) -> Vec<String> {
    let first_statements: Vec<bool> = {
        let mut seen = HashSet::with_capacity(mime_types.len());
        mime_types
            .iter()
            .map(|mime_type| seen.insert(mime_type.as_str()))
            .collect()
    };
    mime_types
        .into_iter()
        .zip(first_statements)
        .filter_map(|(mime_type, first)| first.then_some(mime_type))
        .collect()
}

/// Cancels a refused `WlDataSource` only for protocol >= v3; below v3, `cancelled` solely means
/// replacement by another source, so older clients are left unnotified.
pub(super) fn cancel_refused_data_source(source: &WlDataSource) {
    if source.version() >= 3 {
        source.cancelled();
    }
}

/// Max MIME names per data source (duplicates included; real apps offer 5-50), bounding memory and
/// main-loop replay because Smithay retains and broadcasts the entire list.
const DATA_SOURCE_MIME_NAMES_MAX: usize = 1024;

/// Capped well inside the 1 MiB per-client socket send buffer (real offers stay under ~3 KiB)
/// because each offered MIME name is re-sent to every receiver and a burst past the buffer
/// disconnects unread clients.
const DATA_SOURCE_MIME_BYTES_MAX: usize = 64 * 1024;

/// Bounds X11 MIME names (which may reach 65535 bytes vs ~100 in practice and Wayland's own message
/// limit) so a single `wl_data_offer.offer` cannot crowd libwayland's connection buffer and
/// disconnect receivers.
const DATA_SOURCE_MIME_NAME_BYTES_MAX: usize = 1024;

/// Preserves X11 selection order and deduplicates up to the Wayland source limits; overlong names
/// (> [`DATA_SOURCE_MIME_NAME_BYTES_MAX`]) and entries past [`DATA_SOURCE_MIME_NAMES_MAX`] or
/// [`DATA_SOURCE_MIME_BYTES_MAX`] are omitted rather than truncated.
pub(super) fn x11_offer_mime_types(mime_types: Vec<String>) -> Vec<String> {
    let stated = mime_types.len();
    let mut bytes = 0_usize;
    let offered = distinct_mime_types(mime_types)
        .into_iter()
        .filter(|mime_type| mime_type.len() <= DATA_SOURCE_MIME_NAME_BYTES_MAX)
        .take(DATA_SOURCE_MIME_NAMES_MAX)
        .take_while(|mime_type| {
            bytes = bytes.saturating_add(mime_type.len());
            bytes <= DATA_SOURCE_MIME_BYTES_MAX
        })
        .collect::<Vec<_>>();
    if offered.len() == DATA_SOURCE_MIME_NAMES_MAX || bytes > DATA_SOURCE_MIME_BYTES_MAX {
        debug!(
            event = "data_source_offer_limit",
            stated,
            offered = offered.len(),
            "ignoring further media types an X selection offers"
        );
    }
    offered
}

#[derive(Default)]
pub(super) struct OfferedMimeNames {
    names: usize,
    bytes: usize,
    /// Whether an offer has already been refused, so the source's offer
    /// stays a prefix of what it stated and is logged about once.
    full: bool,
}

impl WaylandState {
    /// Records `mime_type` if within limits; once any entry exceeds a limit, it and all later
    /// offers are ignored (the protocols have no error for this) so the copy retains a usable
    /// prefix.
    pub(super) fn admit_offered_mime_type(&mut self, source: &ObjectId, mime_type: &str) -> bool {
        let offered = self.offered_mime_names.entry(source.clone()).or_default();
        if offered.full
            || offered.names >= DATA_SOURCE_MIME_NAMES_MAX
            || offered.bytes.saturating_add(mime_type.len()) > DATA_SOURCE_MIME_BYTES_MAX
        {
            if !offered.full {
                offered.full = true;
                debug!(
                    event = "data_source_offer_limit",
                    names = offered.names,
                    bytes = offered.bytes,
                    "ignoring further media types a data source offers"
                );
            }
            return false;
        }
        offered.names += 1;
        offered.bytes += mime_type.len();
        true
    }

    pub(super) fn forget_offered_mime_names(&mut self, source: &ObjectId) {
        self.offered_mime_names.remove(source);
    }
}

impl WaylandState {
    pub(super) fn supersede_clipboard_intent(&mut self) -> u64 {
        self.clipboard_capture_workers.cancel();
        self.clipboard_intent = self.clipboard_intent.saturating_add(1);
        self.clipboard_intent
    }
    pub(super) fn invalidate_clipboard_capture(&mut self) -> u64 {
        self.clipboard_picture_job = self.clipboard_picture_job.saturating_add(1);
        self.advance_clipboard_revision()
    }

    fn advance_clipboard_revision(&mut self) -> u64 {
        self.supersede_clipboard_intent();
        self.clipboard_revision = self.clipboard_revision.saturating_add(1);
        self.clipboard_client_source = None;
        self.clipboard_derived.invalidate(self.clipboard_revision);
        // Dropping the pending paste descriptors closes them immediately, signaling EOF (empty
        // selection) so waiting applications do not hang.
        self.pending_clipboard_conversions.clear();
        self.clipboard_revision
    }

    pub(super) fn offered_clipboard_mime_types(&self, natural: &[String]) -> Vec<String> {
        let derived = derived_clipboard_mime_types(
            &self.desktop.manifest.policy.clipboard_conversions,
            natural,
        );
        natural.iter().cloned().chain(derived).collect()
    }

    pub(super) fn clipboard_transfer_x11_pin(&self) -> Option<(XwmId, u64)> {
        if let Some(backup) = self
            .clipboard_capture_workers
            .backup
            .as_ref()
            .filter(|backup| backup.proxy)
        {
            return Some((backup.x11_owner?, backup.x11_epoch?));
        }
        let offer = self.clipboard_offer.as_ref()?;
        Some((offer.x11_owner?, offer.x11_epoch?))
    }

    pub(super) fn clipboard_transfer_proxy(&self) -> Option<SelectionSource> {
        self.clipboard_capture_workers
            .backup
            .as_ref()
            .filter(|backup| backup.proxy)
            .and_then(|backup| backup.source.clone())
    }

    pub(super) fn clipboard_transfer_principal(
        &self,
    ) -> Option<(String, DesktopApplicationInstance)> {
        if let Some(source) = &self.clipboard_client_source {
            if !source.is_alive() {
                return None;
            }
            return source
                .client()
                .and_then(|client| self.transfer_principal(&client));
        }
        if let Some(backup) = self
            .clipboard_capture_workers
            .backup
            .as_ref()
            .filter(|backup| backup.proxy)
        {
            if let Some(source) = &backup.source {
                if !source.is_alive() {
                    return None;
                }
                return source
                    .client()
                    .and_then(|client| self.transfer_principal(&client));
            }
            if let Some(xwm) = backup.x11_owner {
                return self
                    .xwayland_launch_identity(xwm)
                    .map(|(instance, id)| (id, instance));
            }
        }
        let held = current_data_device_selection_userdata(&self.seat)?;
        if let ClipboardSelection::X11(xwm, _, _) = &*held {
            self.xwayland_launch_identity(*xwm)
                .map(|(instance, id)| (id, instance))
        } else {
            None
        }
    }

    pub(super) fn serve_owned_clipboard(
        &mut self,
        contents: &BTreeMap<String, Arc<ClipboardPayload>>,
        mime_type: String,
        fd: OwnedFd,
    ) {
        // A retained old offer cannot serve an automatic backup after a valid
        // clear or a newer Copy. Already-admitted paste workers keep their lease.
        let current = current_data_device_selection_userdata(&self.seat).is_some_and(|held|
            matches!(&*held, ClipboardSelection::Composed(current) if std::ptr::eq(current.as_ref(), contents)));
        if !current {
            return;
        }
        if let Some(backup) = self
            .clipboard_capture_workers
            .backup
            .as_ref()
            .filter(|backup| {
                backup.proxy
                    && backup
                        .captured
                        .as_ref()
                        .is_some_and(|held| std::ptr::eq(held.as_ref(), contents))
            })
        {
            if backup.natural.contains(&mime_type) && !contents.contains_key(&mime_type) {
                if let Some(source) = &backup.source {
                    if source.is_alive() {
                        source.send(mime_type, fd);
                    }
                } else if let Some(owner) = backup.x11_owner {
                    self.read_x11_selection(SelectionTarget::Clipboard, owner, mime_type, fd);
                }
                return;
            }
        }
        match owned_clipboard_answer(
            contents,
            &self.clipboard_derived,
            &self.desktop.manifest.policy.clipboard_conversions,
            &mime_type,
        ) {
            OwnedClipboardAnswer::Held => {
                let bytes = contents
                    .get(&mime_type)
                    .cloned()
                    .expect("a held answer names a representation this selection carries");
                serve_clipboard_payload(mime_type, bytes, fd);
                return;
            }
            OwnedClipboardAnswer::Derived => {
                let bytes = self
                    .clipboard_derived
                    .get(&mime_type)
                    .expect("a derived answer names a representation already produced");
                info!(event = "clipboard_conversion_reused", %mime_type, bytes = bytes.len());
                serve_clipboard_bytes(mime_type, bytes, fd);
                return;
            }
            OwnedClipboardAnswer::Unoffered => {
                warn!(
                    event = "clipboard_paste_rejected",
                    %mime_type,
                    "the selection the broker owns does not offer this media type"
                );
                return;
            }
            OwnedClipboardAnswer::Convert => {}
        }
        let Some(slot) = WaitingClipboardPasteSlot::claim() else {
            warn!(
                event = "clipboard_conversion_refused",
                %mime_type,
                limit = MAX_WAITING_CLIPBOARD_CONVERSIONS,
                "that many pastes are already waiting for a derived representation"
            );
            return;
        };
        // Deferred to the event loop's next turn because seat dispatch lacks the registry and
        // launch machinery; holding `fd` keeps the pasting application waiting.
        self.pending_clipboard_conversions
            .push(PendingClipboardConversion {
                revision: self.clipboard_revision,
                waiting: WaitingClipboardPaste {
                    mime_type,
                    fd,
                    _slot: slot,
                },
            });
    }

    /// Serves preserved compatibility bytes before querying the X server: an X client's exit
    /// arrives asynchronously, so server queries in that window hit a gone owner and return empty
    /// despite preserved bytes.
    pub(super) fn read_x11_selection_or_preserved(
        &mut self,
        ty: SelectionTarget,
        owner: XwmId,
        epoch: u64,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let preserved = matches!(ty, SelectionTarget::Clipboard)
            .then(|| {
                self.clipboard_capture_workers
                    .backup
                    .as_ref()
                    .filter(|backup| {
                        backup.x11_owner == Some(owner) && backup.x11_epoch == Some(epoch)
                    })
                    .and_then(|backup| backup.captured.as_ref())
                    .and_then(|captured| captured.get(&mime_type).cloned())
            })
            .flatten();
        match preserved {
            Some(bytes) => serve_clipboard_payload(mime_type, bytes, fd),
            None => self.read_x11_selection(ty, owner, mime_type, fd),
        }
    }

    pub(super) fn start_clipboard_capture(
        &mut self,
        revision: u64,
        slot: ClipboardCaptureSlot,
        transfers: Vec<(String, OwnedFd)>,
    ) {
        self.clipboard_capture_workers
            .backup
            .get_or_insert_with(|| ClipboardBackup {
                natural: self
                    .clipboard_offer
                    .as_ref()
                    .map_or_else(Vec::new, |offer| offer.mime_types.clone()),
                x11_owner: self
                    .clipboard_offer
                    .as_ref()
                    .and_then(|offer| offer.x11_owner),
                x11_epoch: self
                    .clipboard_offer
                    .as_ref()
                    .and_then(|offer| offer.x11_epoch),
                ..ClipboardBackup::default()
            });
        let intent = self.clipboard_intent;
        let sender = self.clipboard_capture_sender.clone();
        let failure = sender.clone();
        let deadline = CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT);
        let directory = self.clipboard_spool_directory.clone();
        let cancel = match seeddesk_wait::Flag::new() {
            Ok(flag) => Arc::new(flag),
            Err(error) => {
                let _ = failure.send(FinishedClipboardCapture {
                    revision,
                    intent,
                    result: Err(
                        anyhow::Error::new(error).context(ClipboardPreservationCause(
                            ClipboardPreservationFailureKind::Busy,
                        )),
                    ),
                });
                return;
            }
        };
        let worker_cancel = cancel.clone();
        let started = seeddesk_wait::spawn(
            thread::Builder::new().name("seeddesk-clipboard-preserve".to_owned()),
            move || {
                let _slot = slot;
                let result = read_clipboard_transfers(
                    transfers,
                    PRESERVED_CLIPBOARD_MEMORY_BYTES,
                    deadline,
                    &worker_cancel,
                    &directory,
                );
                let _ = sender.send(FinishedClipboardCapture {
                    revision,
                    intent,
                    result,
                });
            },
        );
        match started {
            Ok(worker) => {
                self.clipboard_capture_workers
                    .jobs
                    .retain(|(_, worker)| !worker.is_finished());
                self.clipboard_capture_workers.jobs.push((cancel, worker));
            }
            Err(error) => {
                let _ = failure.send(FinishedClipboardCapture {
                    revision,
                    intent,
                    result: Err(
                        anyhow::Error::new(error).context(ClipboardPreservationCause(
                            ClipboardPreservationFailureKind::Busy,
                        )),
                    ),
                });
            }
        }
    }

    /// Reads only supported backup forms, leaving the live source in control.
    /// Unrecognized offers remain usable while their source is alive.
    pub(super) fn preserve_wayland_clipboard(
        &mut self,
        source: SelectionSource,
        mime_types: Vec<String>,
    ) {
        // Track the current source even when policy excludes every automatic
        // read. Its later destruction must retire the live offer immediately,
        // without retaining secret bytes or borrowing a newer source's identity.
        self.clipboard_capture_workers.backup = Some(ClipboardBackup {
            source: Some(source.clone()),
            natural: mime_types.clone(),
            ..ClipboardBackup::default()
        });
        let revision = self.clipboard_revision;
        if clipboard_backup_mime_types(&mime_types).is_empty() {
            self.clipboard_history_uncaptured(revision);
            return;
        }
        let candidate = self.clipboard_history_source_for_client(source.client().as_ref());
        self.clipboard_history_candidate(candidate);
        let (slot, prepared) = match prepare_clipboard_capture(&mime_types) {
            Ok(capture) => capture,
            Err(error) => {
                self.clipboard_history_uncaptured(revision);
                warn!(
                    event = "clipboard_preservation_refused",
                    error = %format_args!("{error:#}"),
                    mime_types = mime_types.len(),
                    "the client remains the clipboard owner"
                );
                self.pending_client_events.push_from(
                    source.client().map(|client| client.id()),
                    DesktopEvent::ClipboardPreservationFailed {
                        reason: clipboard_preservation_failure_kind(&error),
                    },
                );
                return;
            }
        };
        if prepared.is_empty() {
            return;
        }
        let mut readers = Vec::with_capacity(prepared.len());
        for transfer in prepared {
            let mime_type = transfer.mime_type;
            if let Err(error) =
                request_data_device_client_selection(&self.seat, mime_type.clone(), transfer.writer)
            {
                warn!(
                    event = "clipboard_preservation_refused",
                    %mime_type,
                    %error,
                    "the client remains the clipboard owner"
                );
                self.clipboard_history_uncaptured(revision);
                self.pending_client_events.push_from(
                    source.client().map(|client| client.id()),
                    DesktopEvent::ClipboardPreservationFailed {
                        reason: ClipboardPreservationFailureKind::SourceUnreadable,
                    },
                );
                return;
            }
            readers.push((mime_type, transfer.reader));
        }
        self.start_clipboard_capture(revision, slot, readers);
    }

    /// A source setting the selection it already holds is being installed
    /// again, not replaced: the reset that follows must not cancel it.
    pub(super) fn keep_clipboard_source_on_reset(&mut self, source: &ObjectId) {
        if let Some(backup) = self.clipboard_capture_workers.backup.as_mut() {
            if backup
                .source
                .as_ref()
                .is_some_and(|held| held.id() == *source)
            {
                backup.proxy = false;
            }
        }
    }

    /// Preserves the client source the seat has just installed, whichever
    /// protocol installed it. A source the seat refused is left alone.
    pub(super) fn preserve_installed_clipboard_source(&mut self, source: &ObjectId) {
        let Some(installed) = self
            .clipboard_client_source
            .clone()
            .filter(|installed| installed.id() == *source)
        else {
            return;
        };
        let mime_types = distinct_mime_types(installed.mime_types());
        self.preserve_wayland_clipboard(installed, mime_types);
    }
}

impl Runtime {
    /// Holds a still-current capture in standby. The live owner retains its
    /// full offer and clear/replace authority until its source disappears.
    pub(super) fn finish_clipboard_capture(&mut self, finished: FinishedClipboardCapture) {
        if finished.revision != self.wayland.clipboard_revision
            || finished.intent != self.wayland.clipboard_intent
        {
            debug!(
                event = "clipboard_preservation_superseded",
                revision = finished.revision
            );
            return;
        }
        let captured = match finished.result {
            Ok(captured) if !captured.is_empty() => captured,
            Ok(_) => {
                self.wayland.clipboard_history_uncaptured(finished.revision);
                self.forward_client_events();
                warn!(
                    event = "clipboard_preservation_failed",
                    "the client clipboard supplied no representations"
                );
                self.dispatch_desktop_event(DesktopEvent::ClipboardPreservationFailed {
                    reason: ClipboardPreservationFailureKind::SourceUnreadable,
                });
                return;
            }
            Err(error) => {
                self.wayland.clipboard_history_uncaptured(finished.revision);
                self.forward_client_events();
                warn!(
                    event = "clipboard_preservation_failed",
                    error = %format_args!("{error:#}"),
                    "the client remains the clipboard owner while it is available"
                );
                self.dispatch_desktop_event(DesktopEvent::ClipboardPreservationFailed {
                    reason: clipboard_preservation_failure_kind(&error),
                });
                return;
            }
        };

        let Some(backup) = self.wayland.clipboard_capture_workers.backup.as_mut() else {
            return;
        };
        backup.retained = captured.iter().map(|(mime, _)| mime.clone()).collect();
        let captured: ClipboardHistoryContents = Arc::new(
            captured
                .into_iter()
                .map(|(mime, bytes)| (mime, Arc::new(bytes)))
                .collect(),
        );
        backup.captured = Some(Arc::clone(&captured));
        self.wayland
            .clipboard_history_captured(finished.revision, &captured);
        self.wayland.expose_live_clipboard_conversions();
        self.wayland.activate_clipboard_backup();
        self.forward_client_events();
    }
}

impl WaylandState {
    #[cfg(test)]
    pub(super) fn clipboard_backup_ready(&self) -> bool {
        self.clipboard_capture_workers
            .backup
            .as_ref()
            .is_some_and(|backup| backup.captured.is_some())
    }

    /// Source death is distinct from an accepted clear: clear/replacement calls
    /// invalidate_clipboard_capture and destroys this standby and its identity.
    pub(super) fn clipboard_source_disappeared(&mut self) {
        let native_source = self
            .clipboard_capture_workers
            .backup
            .as_ref()
            .is_some_and(|backup| backup.source.is_some());
        if let Some(backup) = self.clipboard_capture_workers.backup.as_mut() {
            backup.gone = true;
        }
        if native_source {
            clear_data_device_selection(&self.display_handle, &self.seat);
            self.hold_clipboard(None, None);
        }
        // Keep the capture intent: an already admitted read may finish after
        // source destruction and activate only its own complete selected forms.
        self.activate_clipboard_backup();
    }

    /// Add only declared derived forms. Natural forms still go to the live
    /// owner, so passive backup never becomes an unsolicited consumer or takes
    /// the source's clear/replace authority away.
    fn expose_live_clipboard_conversions(&mut self) {
        let Some(backup) = self.clipboard_capture_workers.backup.as_ref() else {
            return;
        };
        if backup.gone
            || backup
                .source
                .as_ref()
                .is_some_and(|source| !source.is_alive())
        {
            return;
        }
        let Some(contents) = backup.captured.clone() else {
            return;
        };
        let selected = contents.keys().cloned().collect::<Vec<_>>();
        let derived = derived_clipboard_mime_types(
            &self.desktop.manifest.policy.clipboard_conversions,
            &selected,
        );
        let mut offered = backup.natural.clone();
        for mime in derived {
            if !offered.contains(&mime) {
                offered.push(mime);
            }
        }
        if offered == backup.natural {
            return;
        }
        let owner = backup.x11_owner;
        let installed = if let Some(source) = &backup.source {
            smithay::wayland::selection::data_device::proxy_data_device_selection(
                &self.display_handle,
                &self.seat,
                source,
                offered.clone(),
                ClipboardSelection::Composed(contents),
            )
        } else {
            set_data_device_selection(
                &self.display_handle,
                &self.seat,
                offered.clone(),
                ClipboardSelection::Composed(contents),
            );
            true
        };
        if installed {
            self.clipboard_capture_workers
                .backup
                .as_mut()
                .expect("the current backup")
                .proxy = true;
            self.hold_clipboard(Some(offered), owner);
        }
    }

    fn activate_clipboard_backup(&mut self) {
        let Some(backup) = self.clipboard_capture_workers.backup.as_mut() else {
            return;
        };
        if !backup.gone
            && !backup
                .source
                .as_ref()
                .is_some_and(|source| !source.is_alive())
        {
            return;
        }
        let Some(captured) = backup.captured.take() else {
            return;
        };
        let bytes = captured
            .values()
            .map(|bytes| u128::from(bytes.len()))
            .sum::<u128>();
        let mime_types = backup.retained.clone();
        // The copy's bytes did not change. Keep in-flight derived reads and
        // their cache on this revision while retiring the capture identity.
        self.supersede_clipboard_intent();
        let offered = self.offered_clipboard_mime_types(&mime_types);
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            offered.clone(),
            ClipboardSelection::Composed(captured),
        );
        self.hold_clipboard(Some(offered.clone()), None);
        info!(
            event = "clipboard_selection_preserved",
            mime_types = %offered.join(" "),
            derived = offered.len() - mime_types.len(),
            bytes = %bytes,
            "the clipboard no longer depends on its source application"
        );
    }
}

impl Runtime {
    /// Runs on the event loop's turn rather than inside seat dispatch because launching converters
    /// requires the registry, launch workspace, and runtime directory root.
    pub(super) fn start_pending_clipboard_conversions(&mut self) {
        if self.wayland.pending_clipboard_conversions.is_empty() {
            return;
        }
        for pending in std::mem::take(&mut self.wayland.pending_clipboard_conversions) {
            self.begin_clipboard_conversion(pending);
        }
    }

    fn begin_clipboard_conversion(&mut self, pending: PendingClipboardConversion) {
        let PendingClipboardConversion { revision, waiting } = pending;
        if revision != self.wayland.clipboard_revision {
            debug!(
                event = "clipboard_conversion_superseded",
                mime_type = %waiting.mime_type,
                revision
            );
            return;
        }
        // Another paste already started this exact conversion. Waiting on it is
        // what keeps one copy from being read twice, and is why a conversion
        // producing several spellings of one thing runs once for all of them.
        if let Some(running) = self.clipboard_conversions.iter_mut().find(|running| {
            running.revision == revision && running.targets.contains(&waiting.mime_type)
        }) {
            running.waiting.push(waiting);
            return;
        }
        let mime_type = waiting.mime_type.clone();
        match self.start_clipboard_conversion(revision, waiting) {
            Ok(()) => {}
            Err(error) => {
                warn!(
                    event = "clipboard_conversion_unstartable",
                    %mime_type,
                    error = %format_args!("{error:#}"),
                    "the paste waiting for it reads an empty selection"
                );
                self.dispatch_desktop_event(DesktopEvent::ClipboardConverted {
                    target_mime_type: mime_type,
                    revision,
                    outcome: ClipboardConversionOutcome::Failed,
                });
            }
        }
    }

    /// Moves the waiting paste descriptor into the running conversion record so every outcome
    /// (success, failure, deadline, or superseded selection) ends that paste cleanly.
    fn start_clipboard_conversion(
        &mut self,
        revision: u64,
        waiting: WaitingClipboardPaste,
    ) -> Result<()> {
        let held = current_data_device_selection_userdata(&self.wayland.seat)
            .map(|held| ClipboardSelection::clone(&held));
        let Some(ClipboardSelection::Composed(contents)) = held else {
            bail!("the desktop no longer owns the bytes this conversion would read");
        };
        let offered = contents.keys().cloned().collect::<Vec<_>>();
        let (conversion, source_mime_type) = clipboard_conversion_for(
            &self.wayland.desktop.manifest.policy.clipboard_conversions,
            &offered,
            &waiting.mime_type,
        )
        .map(|(conversion, source)| (conversion.clone(), source))
        .context("no declared conversion produces this media type from this selection")?;
        let source = Arc::clone(
            contents
                .get(&source_mime_type)
                .context("the selection stopped carrying the form this conversion reads")?,
        );
        let application = self
            .application_registry
            .applications
            .get(&conversion.application_id)
            .with_context(|| {
                format!(
                    "active generation declared a conversion through undeclared application {:?}",
                    conversion.application_id
                )
            })?
            .clone();
        validate_launch_parameters(&application.spec, &conversion.parameters)?;
        let slot = ClipboardConversionSlot::claim()
            .context("the broker is already running the maximum number of clipboard conversions")?;

        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);
        #[cfg(not(test))]
        let local_fixture = false;
        #[cfg(test)]
        let local_fixture = self.application_session.harness.is_some();
        if !local_fixture {
            let cancel = Arc::new(seeddesk_wait::Flag::new()?);
            let worker_cancel = cancel.clone();
            let targets = conversion.target_mime_types.clone();
            let completion_targets = targets.clone();
            let asked = waiting.mime_type.clone();
            self.start_cancellable_remote_helper(serial, application, conversion.parameters.clone(), ApplicationStart {
                admission: None,
                retained_control: None,
                program_image: None,
                required_executable: None, half: ApplicationHalf::Window,
                standard_input: crate::spawner::Stream::Piped,
                standard_output: Some(crate::spawner::Stream::Piped), activation_token: None,
            }, cancel.clone(), Vec::new(), move |runtime, result| {
                let result = (|| -> Result<()> {
                    let helper = result?;
                    ensure!(runtime.running.load(Ordering::Acquire) && !worker_cancel.is_raised()
                        && runtime.wayland.clipboard_revision == revision, "clipboard conversion superseded before startup");
                    let index = runtime.clipboard_conversions.iter().position(|running|
                        running.revision == revision && running.targets == completion_targets)
                        .context("clipboard conversion retired before startup")?;
                    let (runtime_directory, _, started) = runtime.adopt_remote_helper(helper);
                    let mut child = started.child;
                    let process = PendingClipboardConversionProcess {
                        input: child.stdin.take(), output: child.stdout.take(), child: Some(child),
                        socket_guard: Some(started.socket_guard), runtime_directory: Some(runtime_directory),
                    };
                    ensure!(process.input.is_some() && process.output.is_some(),
                        "the clipboard converter started without the descriptors it is fed through");
                    let finished = runtime.clipboard_conversion_sender.clone();
                    let worker_targets = completion_targets.clone();
                    let worker = seeddesk_wait::spawn(thread::Builder::new().name("seeddesk-clipboard-convert".to_owned()), move || {
                        let _slot = slot;
                        run_clipboard_conversion(ClipboardConversionRun { revision, targets: worker_targets,
                            process, source, timeout: Duration::from_millis(conversion.timeout_millis),
                            limit: usize::try_from(conversion.max_output_bytes).unwrap_or(usize::MAX) }, &worker_cancel, &finished);
                    })?;
                    runtime.clipboard_conversions[index].worker = Some(worker);
                    info!(event = "clipboard_conversion_started", application_id = %conversion.application_id,
                        source_mime_type = %source_mime_type, target_mime_type = %asked, revision,
                        timeout_millis = conversion.timeout_millis);
                    Ok(())
                })();
                if let Err(error) = result {
                    warn!(event = "clipboard_conversion_unstartable", target_mime_type = %asked,
                        error = %format_args!("{error:#}"), "the paste waiting for it reads an empty selection");
                    runtime.finish_clipboard_conversion(FinishedClipboardConversion { revision,
                        targets: completion_targets, outcome: ClipboardConversionOutcome::Failed, produced: Vec::new() });
                }
            })?;
            self.clipboard_conversions.push(RunningClipboardConversion {
                revision,
                targets,
                waiting: vec![waiting],
                cancel,
                worker: None,
            });
            return Ok(());
        }
        #[cfg(not(test))]
        unreachable!("production clipboard converters use the fixed spawner");
        #[cfg(test)]
        {
            let runtime_directory = create_application_runtime_directory(
                &self.application_runtime_root,
                &conversion.application_id,
                serial,
                &self.application_session,
            )?;
            let cancel = match seeddesk_wait::Flag::new() {
                Ok(cancel) => Arc::new(cancel),
                Err(error) => {
                    remove_application_runtime_directory(&runtime_directory);
                    return Err(error).context("make the flag that cancels a clipboard conversion");
                }
            };
            let started = headless::converters::spawn(self, &application, &conversion.parameters);
            let StartedApplication {
                admission: _,
                mut child,
                socket_guard,
                // The pipe is read until the helper ends; its tail is for crash capsules.
                output: _,
            } = match started {
                Ok(started) => started,
                Err(error) => {
                    remove_application_runtime_directory(&runtime_directory);
                    return Err(error);
                }
            };
            let input = child.stdin.take();
            let output = child.stdout.take();
            let process = PendingClipboardConversionProcess {
                child: Some(child),
                input,
                output,
                socket_guard: Some(socket_guard),
                runtime_directory: Some(runtime_directory),
            };
            if process.input.is_none() || process.output.is_none() {
                bail!("the clipboard converter started without the descriptors it is fed through");
            }
            let worker_cancel = Arc::clone(&cancel);
            let finished = self.clipboard_conversion_sender.clone();
            let targets = conversion.target_mime_types.clone();
            let worker_targets = targets.clone();
            let timeout = Duration::from_millis(conversion.timeout_millis);
            let limit = usize::try_from(conversion.max_output_bytes).unwrap_or(usize::MAX);
            let worker = seeddesk_wait::spawn(
                thread::Builder::new().name("seeddesk-clipboard-convert".to_owned()),
                move || {
                    // One slot covers the whole run and is given back only after
                    // the program has ended and been reaped.
                    let _slot = slot;
                    run_clipboard_conversion(
                        ClipboardConversionRun {
                            revision,
                            targets: worker_targets,
                            process,
                            source,
                            timeout,
                            limit,
                        },
                        &worker_cancel,
                        &finished,
                    );
                },
            )
            .context("start the thread that runs a clipboard conversion")?;
            info!(
                event = "clipboard_conversion_started",
                application_id = %conversion.application_id,
                source_mime_type = %source_mime_type,
                target_mime_type = %waiting.mime_type,
                revision,
                timeout_millis = conversion.timeout_millis
            );
            self.clipboard_conversions.push(RunningClipboardConversion {
                revision,
                targets,
                waiting: vec![waiting],
                cancel,
                worker: Some(worker),
            });
            Ok(())
        }
    }

    pub(super) fn finish_clipboard_conversion(&mut self, finished: FinishedClipboardConversion) {
        let Some(index) = self.clipboard_conversions.iter().position(|running| {
            running.revision == finished.revision && running.targets == finished.targets
        }) else {
            return;
        };
        let mut running = self.clipboard_conversions.remove(index);
        if let Some(worker) = running.worker.take() {
            let _ = worker.join();
        }
        let waiting = std::mem::take(&mut running.waiting);
        // Selection changed mid-conversion; drop `waiting` descriptors rather than filling them so
        // obsolete pastes end with EOF instead of hanging.
        if finished.revision != self.wayland.clipboard_revision {
            debug!(
                event = "clipboard_conversion_superseded",
                revision = finished.revision
            );
            return;
        }
        let produced = Arc::new(finished.produced);
        let retained = clipboard_conversion_retained(finished.outcome);
        if retained {
            // Held under every name the declaration produces, so the second
            // paste — including one asking for another spelling of the same
            // thing — is answered without starting anything.
            self.wayland
                .clipboard_derived
                .retain(finished.revision, &finished.targets, &produced);
        }
        let asked = waiting
            .first()
            .map(|paste| paste.mime_type.clone())
            .unwrap_or_else(|| {
                finished
                    .targets
                    .first()
                    .cloned()
                    .unwrap_or_else(String::new)
            });
        // Log before spawning per-paste writer threads (`serve_clipboard_bytes`), which log upon
        // reader completion; logging afterward would invert the journal order.
        info!(
            event = "clipboard_conversion_finished",
            target_mime_type = %asked,
            revision = finished.revision,
            bytes = produced.len(),
            outcome = match finished.outcome {
                ClipboardConversionOutcome::Converted => "converted",
                ClipboardConversionOutcome::Empty => "empty",
                ClipboardConversionOutcome::Failed => "failed",
                ClipboardConversionOutcome::TimedOut => "timed_out",
            }
        );
        for paste in waiting {
            if retained {
                serve_clipboard_bytes(paste.mime_type, Arc::clone(&produced), paste.fd);
            }
        }
        self.dispatch_desktop_event(DesktopEvent::ClipboardConverted {
            target_mime_type: asked,
            revision: finished.revision,
            outcome: finished.outcome,
        });
    }

    pub(super) fn stop_every_clipboard_conversion(&mut self) {
        for running in &self.clipboard_conversions {
            running.cancel.raise();
        }
        let stopping = CLIPBOARD_CONVERSION_STOP.within(Duration::from_secs(2));
        for running in &mut self.clipboard_conversions {
            let Some(worker) = running.worker.take() else {
                continue;
            };
            if worker.wait(&stopping).unwrap_or(false) {
                let _ = worker.join();
            } else {
                warn!(
                    event = "clipboard_conversion_unfinished",
                    "the session stopped before this conversion's worker finished"
                );
            }
        }
        self.clipboard_conversions.clear();
    }
}

impl SelectionHandler for WaylandState {
    type SelectionUserData = ClipboardSelection;

    /// A Wayland client took the desktop's clipboard. Each X server owns a
    /// clipboard of its own that its clients paste from: the X server of the
    /// launch being worked in is told at once, another when its launch becomes
    /// that one.
    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if seat != self.seat {
            return;
        }
        if ty != SelectionTarget::Clipboard {
            return;
        }
        let offered = source
            .as_ref()
            .map(|source| distinct_mime_types(source.mime_types()));
        self.invalidate_clipboard_capture();
        self.clipboard_history_replaced(source.is_none());
        self.clipboard_client_source = source;
        self.hold_clipboard(offered, None);
    }

    fn receive_selection(
        &mut self,
        ty: SelectionTarget,
        source: SelectionSource,
        offer: smithay::wayland::selection::SelectionOffer,
        mime: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
    ) {
        if self.data_control_read_withheld(&offer) {
            return;
        }
        if ty == SelectionTarget::Clipboard {
            self.queue_selection_receive(source, offer, mime, fd);
        } else if !self
            .desktop
            .manifest
            .policy
            .transfer_mediations
            .iter()
            .any(|rule| rule.mime_type == mime)
        {
            source.send(mime, fd);
        }
    }

    fn send_selection_to(
        &mut self,
        ty: SelectionTarget,
        offer: smithay::wayland::selection::SelectionOffer,
        mime: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if self.data_control_read_withheld(&offer) {
            return;
        }
        self.queue_owned_selection_receive(ty, user_data.clone(), offer, mime, fd);
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        match user_data {
            ClipboardSelection::Composed(contents) => {
                let contents = Arc::clone(contents);
                self.serve_owned_clipboard(&contents, mime_type, fd);
            }
            ClipboardSelection::X11(xwm, _, epoch) => {
                self.read_x11_selection_or_preserved(ty, *xwm, *epoch, mime_type, fd);
            }
        }
    }
}

impl DataDeviceHandler for WaylandState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

/// Smithay registers newly created `wl_data_device`s without offering the current selection;
/// delegate first, then push what the seat already holds for that client.
impl Dispatch<WlDataDeviceManager, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        data: &(),
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let made_device = matches!(
            request,
            wl_data_device_manager::Request::GetDataDevice { .. }
        );
        <DataDeviceState as Dispatch<WlDataDeviceManager, (), WaylandState>>::request(
            state, client, resource, request, data, handle, data_init,
        );
        if made_device {
            state.offer_clipboard_to_new_device(client);
        }
    }
}

/// Intercepts `wl_data_device`: blocks `xdg-toplevel-drag` DnD-only sources from clipboard reuse,
/// relays window-carrying drags via server grab so drops notify the owner, and checks press
/// ownership (Smithay checks only serial).
impl Dispatch<WlDataDevice, DataDeviceUserData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_device::Request::SetSelection {
            source: Some(source),
            ..
        } = &request
        {
            let has_toplevel_drag = state
                .toplevel_drags
                .iter()
                .any(|session| session.source == *source);
            if !data_source_may_be_selection(has_toplevel_drag, state.data_source_use(source)) {
                source.post_error(
                    wl_data_source::Error::InvalidSource,
                    "data source is reserved for drag-and-drop",
                );
                return;
            }
        }
        if let wl_data_device::Request::SetSelection { source, .. } = &request {
            if state.window_clipboard_selection(client, source.clone()) {
                if let Some(source) = source {
                    state.remember_data_source_use(source, DataSourceUse::Selection);
                }
                return;
            }
        }
        if let wl_data_device::Request::StartDrag {
            source: Some(source),
            ..
        } = &request
        {
            if state.start_x11_source_drag(client, source) {
                return;
            }
        }
        if let wl_data_device::Request::StartDrag {
            source: Some(source),
            origin,
            serial,
            ..
        } = &request
        {
            if state.start_window_drag(client, source, origin, Serial::from(*serial)) {
                state.remember_data_source_use(source, DataSourceUse::DragAndDrop);
                return;
            }
        }
        if let wl_data_device::Request::StartDrag { source, serial, .. } = &request {
            if !state.drag_grab_began_on_client(client, Serial::from(*serial)) {
                debug!(
                    event = "client_drag_refused",
                    "a drag cited a press the person did not make on its program"
                );
                if let Some(source) = source {
                    cancel_refused_data_source(source);
                }
                return;
            }
        }
        let mut preserve = None;
        if let wl_data_device::Request::StartDrag {
            source: Some(source),
            icon,
            serial,
            ..
        } = &request
        {
            let carries_window = state
                .toplevel_drags
                .iter()
                .any(|session| session.source == *source);
            let seat = state.seat.clone();
            if carries_window
                && state.relay_window_carrying_drag(
                    resource,
                    &seat,
                    source,
                    icon.clone(),
                    Serial::from(*serial),
                )
            {
                return;
            }
        }
        if let wl_data_device::Request::SetSelection {
            source: Some(source),
            ..
        } = &request
        {
            // Smithay accepts a selection only from the focused client. Keep
            // the role record aligned with that decision so an ignored request
            // does not poison a later legitimate DnD use by the same source.
            if state.keyboard.client_of_object_has_focus(&resource.id()) {
                state.keep_clipboard_source_on_reset(&source.id());
                state.remember_data_source_use(source, DataSourceUse::Selection);
                preserve = Some(source.clone());
            }
        }
        state.drag_start_pointer = match &request {
            wl_data_device::Request::StartDrag { serial, .. } => {
                state.pointer.has_grab(Serial::from(*serial))
            }
            _ => false,
        };
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, WaylandState>>::request(
            state, client, resource, request, data, handle, data_init,
        );
        state.drag_start_pointer = false;
        // Smithay installs a client's new selection only inside the delegate
        // above. Ask it for every representation afterwards, while the source
        // is definitely current and before its application can close.
        if let Some(source) = preserve {
            state.preserve_installed_clipboard_source(&source.id());
        }
    }
    fn destroyed(
        state: &mut Self,
        client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &WlDataDevice,
        data: &DataDeviceUserData,
    ) {
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::destroyed(
            state, client, resource, data,
        );
    }
}

impl Dispatch<WlDataSource, DataSourceUserData> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlDataSource,
        request: wl_data_source::Request,
        data: &DataSourceUserData,
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_source::Request::Offer { mime_type } = &request {
            if !state.admit_offered_mime_type(&resource.id(), mime_type) {
                return;
            }
        }
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, WaylandState>>::request(
            state, client, resource, request, data, handle, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &WlDataSource,
        data: &DataSourceUserData,
    ) {
        state.forget_offered_mime_names(&resource.id());
        state.cancel_drag_for_source(resource);
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, WaylandState>>::destroyed(
            state, client_id, resource, data,
        );
        if state
            .clipboard_capture_workers
            .backup_source()
            .is_some_and(|held| held.id() == resource.id())
        {
            state.clipboard_source_disappeared();
        }
        state
            .data_source_uses
            .retain(|(source, _)| source != resource);
    }
}

impl Runtime {
    /// Called only after accessibility aids have accepted the Escape press.
    /// The data-device grab retires offers now and drains the real release.
    pub(crate) fn cancel_active_drag(&mut self) -> bool {
        let seat = self.wayland.seat.clone();
        let cancelled =
            smithay::wayland::selection::data_device::cancel_dnd(&seat, &mut self.wayland);
        self.forward_client_events();
        cancelled
    }
}

impl ClientDndGrabHandler for WaylandState {
    fn receive(
        &mut self,
        source: WlDataSource,
        offer: smithay::wayland::selection::data_device::DndReceiveOffer,
        mime: String,
        fd: OwnedFd,
    ) {
        self.queue_drag_receive(source, offer, mime, fd);
    }

    fn started(&mut self, source: Option<WlDataSource>, icon: Option<WlSurface>, seat: Seat<Self>) {
        if seat != self.seat {
            return;
        }
        self.begin_client_drag(source, icon, self.drag_start_pointer);
    }

    fn dropped(&mut self, target: Option<WlSurface>, validated: bool, seat: Seat<Self>) {
        if seat == self.seat {
            let dropped_window = validated
                .then(|| self.drag_drop_window(target.as_ref()))
                .flatten();
            self.end_client_drag(None, dropped_window);
        }
    }
}

/// The drag half of a relayed drag. Every one of these answers a client's own
/// `wl_data_source`, because the broker only ever relays a drag a client
/// started; see [`WaylandState::relay_window_carrying_drag`].
impl ServerDndGrabHandler for WaylandState {
    type Context = RelayedDrag;

    fn receive(
        &mut self,
        offer: smithay::wayland::selection::data_device::DndReceiveOffer,
        mime: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        relay: &RelayedDrag,
    ) {
        if let Some(source) = relay.source() {
            self.queue_drag_receive(source, offer, mime, fd);
        }
    }

    fn accept(&mut self, mime_type: Option<String>, _seat: Seat<Self>, relay: &RelayedDrag) {
        if let Some(source) = relay.source() {
            source.target(mime_type);
        }
    }
    fn action(&mut self, action: DndAction, _seat: Seat<Self>, relay: &RelayedDrag) {
        if let Some(source) = relay.source() {
            if source.version() >= wl_data_source::EVT_ACTION_SINCE {
                source.action(action);
            }
        }
    }
    fn send(&mut self, mime_type: String, fd: OwnedFd, _seat: Seat<Self>, relay: &RelayedDrag) {
        if let Some(source) = relay.source() {
            source.send(mime_type, fd.as_fd());
        }
    }
    // Physical drop precedes cancellation, so a torn-off window stays here.
    fn dropped(
        &mut self,
        target: Option<WlSurface>,
        validated: bool,
        seat: Seat<Self>,
        relay: &RelayedDrag,
    ) {
        if let Some(source) = relay.drop_performed() {
            if source.version() >= wl_data_source::EVT_DND_DROP_PERFORMED_SINCE {
                source.dnd_drop_performed();
            }
        }
        let dropped_window = (seat == self.seat && validated)
            .then(|| self.drag_drop_window(target.as_ref()))
            .flatten();
        self.end_client_drag(Some(relay.id()), dropped_window);
    }
    fn cancelled(&mut self, _seat: Seat<Self>, relay: &RelayedDrag) {
        if let Some(source) = relay.complete(RelayPhase::Cancelled) {
            source.cancelled();
        }
        // The exact grab identity also handles source disappearance and late
        // offer cancellation: neither can retire a newer drag on this seat.
        self.end_client_drag(Some(relay.id()), None);
    }
    fn finished(&mut self, _seat: Seat<Self>, relay: &RelayedDrag) {
        if let Some(source) = relay.complete(RelayPhase::Finished) {
            if source.version() >= wl_data_source::EVT_DND_FINISHED_SINCE {
                source.dnd_finished();
            }
        }
    }
}

impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for WaylandState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelDragManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } => {
                let already_has_drag = state
                    .toplevel_drags
                    .iter()
                    .any(|session| session.source == data_source);
                if !data_source_may_create_toplevel_drag(
                    already_has_drag,
                    state.data_source_use(&data_source),
                ) {
                    resource.post_error(
                        xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                        "data_source was already used or has a toplevel drag",
                    );
                    return;
                }
                let drag = data_init.init(id, ());
                state.toplevel_drags.push(ToplevelDragSession {
                    drag,
                    source: data_source,
                    attached: None,
                    lifecycle: ToplevelDragLifecycle::AwaitingDrag,
                    move_button: None,
                });
            }
            xdg_toplevel_drag_manager_v1::Request::Destroy => {}
            _ => unreachable!(),
        }
    }
}

impl Dispatch<XdgToplevelDragV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                let Some(index) = state
                    .toplevel_drags
                    .iter()
                    .position(|session| session.drag == *resource)
                else {
                    return;
                };
                match toplevel_drag_attach_decision(
                    state.toplevel_drags[index].source.alive(),
                    state.toplevel_drags[index].attached.is_some(),
                ) {
                    ToplevelDragAttachDecision::Attach => {}
                    ToplevelDragAttachDecision::Inert => return,
                    ToplevelDragAttachDecision::AlreadyAttached => {
                        resource.post_error(
                            xdg_toplevel_drag_v1::Error::ToplevelAttached,
                            "valid toplevel already attached",
                        );
                        return;
                    }
                }
                state.toplevel_drags[index].attached = Some(AttachedToplevel {
                    toplevel,
                    x_offset,
                    y_offset,
                    moving_window: None,
                });
                let source = state.toplevel_drags[index].source.clone();
                state.maybe_begin_toplevel_drag_for_source(&source);
            }
            xdg_toplevel_drag_v1::Request::Destroy => {
                let Some(index) = state
                    .toplevel_drags
                    .iter()
                    .position(|session| session.drag == *resource)
                else {
                    return;
                };
                if !state.toplevel_drags[index]
                    .lifecycle
                    .may_destroy(state.toplevel_drags[index].source.alive())
                {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::OngoingDrag,
                        "drag has not ended",
                    );
                    return;
                }
                state.toplevel_drags.remove(index);
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &XdgToplevelDragV1, _data: &()) {
        state
            .toplevel_drags
            .retain(|session| session.drag != *resource);
    }
}

impl WaylandState {
    /// Only the initiating contact of a live data-device grab picks a drop
    /// destination during motion. Other contacts keep their Down capture.
    pub(super) fn touch_drag_owns_contact(&self, slot: smithay::backend::input::TouchSlot) -> bool {
        use smithay::wayland::selection::data_device::{DnDGrab, ServerDnDGrab};
        self.active_drag.is_some()
            && self
                .touch
                .with_grab(|_, grab| {
                    (grab.downcast_ref::<DnDGrab<Self>>().is_some()
                        || grab.downcast_ref::<ServerDnDGrab<Self>>().is_some())
                        && grab.start_data().slot == slot
                })
                .unwrap_or(false)
    }

    pub(super) fn data_source_use(&self, source: &WlDataSource) -> Option<DataSourceUse> {
        self.data_source_uses
            .iter()
            .find_map(|(candidate, usage)| (candidate == source).then_some(*usage))
    }

    fn remember_data_source_use(&mut self, source: &WlDataSource, usage: DataSourceUse) {
        if self.data_source_use(source).is_none() {
            self.data_source_uses.push((source.clone(), usage));
        }
    }

    fn cancel_drag_for_source(&mut self, source: &WlDataSource) {
        use smithay::wayland::selection::data_device::{DnDGrab, ServerDnDGrab};
        macro_rules! owns {
            ($device:expr) => {
                $device
                    .with_grab(|_, grab| {
                        grab.downcast_ref::<DnDGrab<Self>>()
                            .is_some_and(|grab| grab.source() == Some(source))
                            || grab
                                .downcast_ref::<ServerDnDGrab<Self>>()
                                .is_some_and(|grab| grab.context().owns_source(source))
                    })
                    .unwrap_or(false)
            };
        }
        let owns = self
            .seat
            .get_pointer()
            .is_some_and(|pointer| owns!(pointer))
            || self.seat.get_touch().is_some_and(|touch| owns!(touch));
        if owns {
            let seat = self.seat.clone();
            smithay::wayland::selection::data_device::cancel_dnd(&seat, self);
        }
    }

    /// Security check: Wayland serials share one global counter, so checking only the serial would
    /// let any client guess a press serial and hijack another client's gesture; X bridge and
    /// window-controlled launches use their own prior checks.
    fn drag_grab_began_on_client(&self, client: &Client, serial: Serial) -> bool {
        use smithay::wayland::seat::WaylandFocus;
        let owned = |surface: Option<WlSurface>| {
            surface
                .and_then(|surface| surface.client())
                .is_some_and(|owner| owner == *client)
        };
        // Smithay tries the pointer's grab first and the touch's second; the
        // grab judged here is the one it would take.
        if self.pointer.has_grab(serial) {
            return owned(
                self.pointer
                    .grab_start_data()
                    .and_then(|start| start.focus)
                    .and_then(|(focus, _)| focus.wl_surface().map(|surface| surface.into_owned())),
            );
        }
        if self.touch.has_grab(serial) {
            return owned(
                self.touch
                    .grab_start_data()
                    .and_then(|start| start.focus)
                    .map(|(surface, _)| surface),
            );
        }
        false
    }

    /// Resolves the canonical window that accepted a drop on `target`, if any.
    ///
    /// Native Wayland drops name a surface belonging directly to that window
    /// (or one of its subsurfaces or popups). Drops onto Xwayland windows are
    /// routed through that X server's persistent drag bridge surface, so they
    /// resolve to the canonical X11 window standing under the pointer on that
    /// exact X server.
    fn drag_drop_window(&self, target: Option<&WlSurface>) -> Option<u64> {
        let target = target?;
        let window = self.window_drawing(target).or_else(|| {
            let client = target.client()?;
            let instance = self.xwayland.iter().find(|instance| {
                instance
                    .drag_bridge
                    .as_ref()
                    .is_some_and(|bridge| bridge.client == client.id())
            })?;
            let (surface, _) = self.pointer_focus_at(self.pointer_positions.input)?;
            let owner = surface.client()?;
            (owner.id() == instance.client.id())
                .then(|| self.window_drawing(&surface))
                .flatten()
        })?;
        (!self.window_client_is_controlled(window)).then_some(window)
    }

    /// One client drag has begun, however the broker is carrying it.
    pub(super) fn begin_client_drag(
        &mut self,
        source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        native: bool,
    ) -> crate::desktop_protocol::DesktopDragId {
        self.end_client_drag(None, None);
        let id = crate::desktop_protocol::DesktopDragId(self.next_drag_id);
        self.next_drag_id = self
            .next_drag_id
            .checked_add(1)
            .expect("drag identity space exhausted");
        let native_files = native
            && source.as_ref().is_some_and(|source| {
                with_source_metadata(source, |metadata| {
                    metadata
                        .mime_types
                        .iter()
                        .any(|mime| mime == "text/uri-list")
                })
                .unwrap_or(false)
            });
        let drag = crate::desktop_protocol::ActiveDrag { id, native_files };
        self.active_drag = Some(drag);
        // The start is charged to `requester` (clients can restart drags while holding a button),
        // whereas the single corresponding end event is uncharged so it still reaches the desktop
        // if the client exits.
        let requester = source
            .as_ref()
            .and_then(WlDataSource::client)
            .or_else(|| icon.as_ref().and_then(WlSurface::client))
            .or_else(|| {
                self.pointer
                    .grab_start_data()
                    .and_then(|start| start.focus)
                    .and_then(|(focus, _)| focus.wl_surface().and_then(|surface| surface.client()))
            })
            .map(|client| client.id());
        self.pending_client_events.push_from(
            requester,
            DesktopEvent::DragStateChanged {
                drag,
                active: true,
                dropped_window: None,
            },
        );
        self.start_client_dnd_icon(icon);
        // DnD grab installation clears normal pointer focus, and pre-drag motion cannot stand in
        // for the drag's first enter; defer clearing `last_pointer_delivery` and resyncing focus
        // via `insert_idle` until Smithay installs the grab.
        self.loop_handle.insert_idle(move |runtime| {
            if runtime
                .wayland
                .active_drag
                .is_some_and(|drag| drag.id == id)
            {
                runtime.wayland.last_pointer_delivery = None;
                runtime
                    .wayland
                    .synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
            }
        });
        // Every X server this desktop is running needs something able to offer
        // this drag to its windows, and the drag has already begun: whether it
        // crosses onto one of them is the pointer's business from here.
        self.x_drag_bridges_requested = true;
        let Some(source) = source else {
            return id;
        };
        self.remember_data_source_use(&source, DataSourceUse::DragAndDrop);
        let move_button = held_toplevel_drag_button(
            self.pointer.grab_start_data().map(|start| start.button),
            &self.pressed_pointer_buttons,
        );
        for session in &mut self.toplevel_drags {
            if session.source == source {
                session.lifecycle = ToplevelDragLifecycle::Active;
                session.move_button = move_button;
            }
        }
        self.maybe_begin_toplevel_drag_for_source(&source);
        id
    }

    /// The pointer came up and the drag is over, whatever became of it. Any
    /// window the drag was carrying stops following the pointer and keeps the
    /// place it was left in.
    fn end_client_drag(
        &mut self,
        expected: Option<crate::desktop_protocol::DesktopDragId>,
        dropped_window: Option<u64>,
    ) {
        let Some(drag) = self
            .active_drag
            .filter(|drag| expected.is_none_or(|id| id == drag.id))
        else {
            return;
        };
        self.active_drag = None;
        self.pending_client_events
            .push(DesktopEvent::DragStateChanged {
                drag,
                active: false,
                dropped_window,
            });
        self.stop_client_dnd_icon();
        for session in &mut self.toplevel_drags {
            if session.lifecycle == ToplevelDragLifecycle::Active {
                session.lifecycle = ToplevelDragLifecycle::Finished;
                session.move_button = None;
                if let Some(attached) = session.attached.as_mut() {
                    if self
                        .pending_move_request
                        .as_ref()
                        .is_some_and(|request| request.drag_id == Some(drag.id))
                    {
                        self.pending_move_request = None;
                    }
                    attached.moving_window = None;
                }
            }
        }
    }

    /// Relays pointer-initiated `xdg_toplevel_drag_v1` drags through `ServerDnDGrab` because
    /// Smithay's client-drag grab omits `dnd_drop_performed` on unaccepted drops (sending torn-off
    /// windows back home), whereas Wayland allows `dnd_drop_performed` before `cancelled`;
    /// non-pointer or grabless requests fall back to Smithay.
    fn relay_window_carrying_drag(
        &mut self,
        device: &WlDataDevice,
        seat: &Seat<Self>,
        source: &WlDataSource,
        icon: Option<WlSurface>,
        serial: Serial,
    ) -> bool {
        let Some(pointer) = seat.get_pointer() else {
            return false;
        };
        if !pointer.has_grab(serial) {
            return false;
        }
        let Some(start_data) = pointer.grab_start_data() else {
            return false;
        };
        let Ok(metadata) = with_source_metadata(source, |metadata| metadata.clone()) else {
            return false;
        };
        if let Some(icon) = &icon {
            if compositor::give_role(icon, DND_ICON_ROLE).is_err() {
                device.post_error(
                    wl_data_device::Error::Role,
                    "Given surface already has an other role",
                );
                return true;
            }
        }
        let display_handle = self.display_handle.clone();
        let seat = seat.clone();
        let location = pointer.current_location();
        let id = self.begin_client_drag(Some(source.clone()), icon, true);
        let relay = RelayedDrag::new(source.clone(), id);
        start_dnd(
            &display_handle,
            &seat,
            self,
            serial,
            Some(start_data),
            None,
            metadata,
            relay,
        );
        // Unlike client-drag grabs, Smithay's server DnD grab keeps existing pointer client focus;
        // clear focus with `None` explicitly so clients do not believe the pointer remains over
        // them during the drag.
        pointer.motion(
            self,
            None,
            &SeatMotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic())
                    .as_millis(),
            },
        );
        true
    }

    /// The window currently attached to an active toplevel drag, which must
    /// not be offered as a DnD target under the pointer.
    pub(super) fn toplevel_drag_excluded_window(&self) -> Option<u64> {
        self.toplevel_drags.iter().find_map(|session| {
            if session.lifecycle != ToplevelDragLifecycle::Active {
                return None;
            }
            let attached = session.attached.as_ref()?;
            self.window_for_xdg_toplevel(&attached.toplevel)
                .filter(|window| window.mapped)
                .map(|window| window.id)
        })
    }

    fn window_for_xdg_toplevel(
        &self,
        toplevel: &xdg_toplevel::XdgToplevel,
    ) -> Option<&WindowRecord> {
        self.windows.iter().find(|window| {
            matches!(
                &window.shell,
                WindowShell::Xdg(surface) if surface.xdg_toplevel() == toplevel
            )
        })
    }

    /// Pointer-to-window-origin grab that places the client's window geometry
    /// under the cursor at the offsets it named, including any chrome the
    /// generation kept outside that geometry.
    fn toplevel_drag_grab_offset(
        &self,
        window: &WindowRecord,
        x_offset: i32,
        y_offset: i32,
    ) -> crate::model::Point {
        let client = window.client_rectangle();
        crate::model::Point {
            x: f64::from(x_offset) + f64::from(client.x) - f64::from(window.rectangle.x),
            y: f64::from(y_offset) + f64::from(client.y) - f64::from(window.rectangle.y),
        }
    }

    pub(super) fn maybe_begin_toplevel_drag_for_window(&mut self, window_id: u64) {
        let Some(source) = self.toplevel_drags.iter().find_map(|session| {
            let attached = session.attached.as_ref()?;
            let window = self.window_for_xdg_toplevel(&attached.toplevel)?;
            (session.lifecycle == ToplevelDragLifecycle::Active
                && window.id == window_id
                && window.mapped)
                .then(|| session.source.clone())
        }) else {
            return;
        };
        self.maybe_begin_toplevel_drag_for_source(&source);
    }

    fn maybe_begin_toplevel_drag_for_source(&mut self, source: &WlDataSource) {
        let Some(index) = self.toplevel_drags.iter().position(|session| {
            &session.source == source && session.lifecycle == ToplevelDragLifecycle::Active
        }) else {
            return;
        };
        let Some(button) = held_toplevel_drag_button(
            self.toplevel_drags[index].move_button,
            &self.pressed_pointer_buttons,
        ) else {
            return;
        };
        let Some(attached) = self.toplevel_drags[index].attached.as_ref() else {
            return;
        };
        let Some(window) = self.window_for_xdg_toplevel(&attached.toplevel) else {
            return;
        };
        if !window.mapped {
            return;
        }
        if self.toplevel_drags[index]
            .attached
            .as_ref()
            .is_some_and(|attached| attached.moving_window == Some(window.id))
        {
            return;
        }
        let grab_offset =
            self.toplevel_drag_grab_offset(window, attached.x_offset, attached.y_offset);
        let window_id = window.id;
        if let Some(attached) = self.toplevel_drags[index].attached.as_mut() {
            attached.moving_window = Some(window_id);
        }
        self.pending_move_request = Some(PendingMoveRequest {
            drag_id: self.active_drag.map(|drag| drag.id),
            window: window_id,
            button,
            move_origin: None,
            grab_offset: Some(grab_offset),
        });
    }

    /// Smithay's DnD grab persists until all held buttons release; if the initiating button
    /// releases while another stays down, reassert the move with that remaining button so the
    /// window tracks until DnD ends.
    pub(super) fn replace_released_toplevel_drag_button(&mut self, released: u32) {
        let held = &self.pressed_pointer_buttons;
        let sources = self
            .toplevel_drags
            .iter_mut()
            .filter(|session| session.lifecycle == ToplevelDragLifecycle::Active)
            .filter_map(|session| {
                let next = toplevel_drag_button_after_release(session.move_button, released, held);
                (next != session.move_button).then(|| {
                    session.move_button = next;
                    if let Some(attached) = session.attached.as_mut() {
                        attached.moving_window = None;
                    }
                    session.source.clone()
                })
            })
            .collect::<Vec<_>>();
        for source in sources {
            self.maybe_begin_toplevel_drag_for_source(&source);
        }
    }

    /// Reconstructs a broker-owned toplevel move after canonical state restore (which intentionally
    /// drops ordinary client moves) from the still-live DnD grab and attachment.
    pub(super) fn rearm_active_toplevel_drag(&mut self) {
        let sources = self
            .toplevel_drags
            .iter_mut()
            .filter(|session| session.lifecycle == ToplevelDragLifecycle::Active)
            .map(|session| {
                if let Some(attached) = session.attached.as_mut() {
                    attached.moving_window = None;
                }
                session.source.clone()
            })
            .collect::<Vec<_>>();
        for source in sources {
            self.maybe_begin_toplevel_drag_for_source(&source);
        }
    }

    pub(super) fn detach_toplevel_drags_for_shell(&mut self, shell: &WindowShell) {
        let WindowShell::Xdg(toplevel) = shell else {
            return;
        };
        let handle = toplevel.xdg_toplevel().clone();
        for session in &mut self.toplevel_drags {
            if session
                .attached
                .as_ref()
                .is_some_and(|attached| attached.toplevel == handle)
            {
                session.attached = None;
            }
        }
    }

    /// Always answers with a configure (even for unchanged mode, per protocol), withholding only
    /// the first configure before role commit since the decoration mode rides with the initial
    /// configure.
    pub(super) fn declare_decoration(&mut self, toplevel: &ToplevelSurface, mode: DecorationMode) {
        let changed = toplevel.with_pending_state(|pending| {
            let changed = pending.decoration_mode != Some(mode);
            pending.decoration_mode = Some(mode);
            changed
        });
        let configured = compositor::with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|data| data.lock().ok())
                .is_some_and(|attributes| attributes.initial_configure_sent)
        });
        if configured {
            toplevel.send_pending_configure();
        }
        if changed {
            // Which side decorates a window decides how much of it the desktop
            // keeps for a title bar, so the generation is owed the state that
            // says so as surely as it is owed a new window.
            self.state_revision = self.state_revision.saturating_add(1);
            self.redraw_requested.everything();
        }
    }
}

/// Interactive move request awaiting the generation (tracking native implicit grab vs weaker X11
/// held-button origin); `button` is always a held physical button in the generation's code space so
/// release can end it, and `grab_offset` anchors `xdg-toplevel-drag`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PendingMoveRequest {
    pub(super) window: u64,
    pub(super) button: u32,
    pub(super) move_origin: Option<MovePressOrigin>,
    pub(super) grab_offset: Option<crate::model::Point>,
    pub(super) drag_id: Option<crate::desktop_protocol::DesktopDragId>,
}

#[derive(Clone, Copy, Debug)]
struct HeldPointerPress {
    serial: Option<Serial>,
    press: PointerPress,
}

#[derive(Default)]
pub(super) struct HeldPointerPresses(HashMap<u32, HeldPointerPress>);

impl HeldPointerPresses {
    pub(super) fn press(&mut self, press: PointerPress) {
        self.0.insert(
            press.button,
            HeldPointerPress {
                serial: None,
                press,
            },
        );
    }

    pub(super) fn delivered(&mut self, button: u32, serial: Serial) {
        if let Some(held) = self.0.get_mut(&button) {
            held.serial = Some(serial);
        }
    }

    pub(super) fn release(&mut self, button: u32) {
        self.0.remove(&button);
    }

    pub(super) fn delivered_serial(&self, button: u32) -> Option<Serial> {
        self.0.get(&button).and_then(|held| held.serial)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn native_origin(&self, button: u32, serial: Serial) -> Option<MovePressOrigin> {
        self.0
            .get(&button)
            .filter(|held| held.serial == Some(serial))
            .map(|held| MovePressOrigin::ImplicitGrab(held.press))
    }

    pub(super) fn inferred_origin(&self, button: u32) -> Option<MovePressOrigin> {
        self.0
            .get(&button)
            .map(|held| MovePressOrigin::CurrentHeld(held.press))
    }
}

/// Pairs an `xdg-toplevel-drag` with its `wl_data_source`; attachment may precede or follow
/// `start_drag` and owns the slot even pre-map until an unmap or role destruction.
#[derive(Debug)]
pub(super) struct ToplevelDragSession {
    drag: XdgToplevelDragV1,
    source: WlDataSource,
    attached: Option<AttachedToplevel>,
    /// Tracks whether the drag is pending, live, or ended; `xdg-toplevel-drag` forbids destruction
    /// before `start_drag` until the underlying DnD has actually ended.
    lifecycle: ToplevelDragLifecycle,
    /// Physical button whose next release ends the generation's window move.
    /// This follows the remaining held buttons when a multi-button DnD
    /// outlives the button that originally began it.
    move_button: Option<u32>,
}

/// Shared grab context (public only for Smithay's opaque handler trait); terminal states release
/// `source` immediately and wire events are emitted after unlocking.
#[derive(Clone, Debug)]
pub struct RelayedDrag(Arc<Mutex<RelayState>>);
#[derive(Debug)]
struct RelayState {
    id: crate::desktop_protocol::DesktopDragId,
    source: Option<WlDataSource>,
    phase: RelayPhase,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayPhase {
    Active,
    Dropped,
    Finished,
    Cancelled,
}
impl RelayedDrag {
    pub(super) fn new(source: WlDataSource, id: crate::desktop_protocol::DesktopDragId) -> Self {
        Self(Arc::new(Mutex::new(RelayState {
            id,
            source: Some(source),
            phase: RelayPhase::Active,
        })))
    }
    fn id(&self) -> crate::desktop_protocol::DesktopDragId {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .id
    }
    fn owns_source(&self, source: &WlDataSource) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .source
            .as_ref()
            == Some(source)
    }
    fn source(&self) -> Option<WlDataSource> {
        // Keep the resource identity until the terminal callback, even when
        // it has died: its destruction must still find and cancel this grab.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .source
            .clone()
            .filter(IsAlive::alive)
    }
    fn drop_performed(&self) -> Option<WlDataSource> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.phase != RelayPhase::Active {
            return None;
        }
        state.phase = RelayPhase::Dropped;
        state.source.clone().filter(IsAlive::alive)
    }
    fn complete(&self, phase: RelayPhase) -> Option<WlDataSource> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.phase != RelayPhase::Dropped
            && !(state.phase == RelayPhase::Active && phase == RelayPhase::Cancelled)
        {
            return None;
        }
        state.phase = phase;
        state.source.take().filter(IsAlive::alive)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DataSourceUse {
    Selection,
    DragAndDrop,
}

pub(super) const fn data_source_may_create_toplevel_drag(
    already_has_drag: bool,
    usage: Option<DataSourceUse>,
) -> bool {
    !already_has_drag && usage.is_none()
}

pub(super) const fn data_source_may_be_selection(
    has_toplevel_drag: bool,
    usage: Option<DataSourceUse>,
) -> bool {
    !has_toplevel_drag && !matches!(usage, Some(DataSourceUse::DragAndDrop))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToplevelDragLifecycle {
    AwaitingDrag,
    Active,
    Finished,
}

impl ToplevelDragLifecycle {
    /// A live source has to reach a real DnD outcome before its drag object may
    /// be destroyed. A destroyed source leaves the extension inert, so there
    /// is no underlying operation left to wait for.
    pub(super) const fn may_destroy(self, source_alive: bool) -> bool {
        !source_alive || matches!(self, Self::Finished)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToplevelDragAttachDecision {
    Inert,
    Attach,
    AlreadyAttached,
}

/// Decides `attach` before mutating resources: the role is active pre-map, so a second attach
/// errors even before the first buffer maps until unmap or destruction.
pub(super) const fn toplevel_drag_attach_decision(
    source_alive: bool,
    already_attached: bool,
) -> ToplevelDragAttachDecision {
    if !source_alive {
        ToplevelDragAttachDecision::Inert
    } else if already_attached {
        ToplevelDragAttachDecision::AlreadyAttached
    } else {
        ToplevelDragAttachDecision::Attach
    }
}

/// Validates Smithay's DnD grab button against currently held physical buttons; VT suspension
/// clears `held_buttons` (release may occur off-desktop), preventing an unendable window move from
/// stale start data.
pub(super) fn held_toplevel_drag_button(
    grab_button: Option<u32>,
    held_buttons: &[u32],
) -> Option<u32> {
    grab_button.filter(|button| held_buttons.contains(button))
}

pub(super) fn toplevel_drag_button_after_release(
    current: Option<u32>,
    released: u32,
    held_buttons: &[u32],
) -> Option<u32> {
    if current == Some(released) {
        held_buttons.last().copied()
    } else {
        current
    }
}

#[derive(Debug)]
struct AttachedToplevel {
    toplevel: xdg_toplevel::XdgToplevel,
    x_offset: i32,
    y_offset: i32,
    /// Canonical window whose move has been forwarded to the generation.
    /// DnD hit-testing excludes the mapped attachment itself, including the
    /// short interval before this marker can be set.
    moving_window: Option<u64>,
}

/// The physical pointer buttons whose evdev code an X server's button number
/// fixes. The rest of X11's numbering is a pointer-map entry rather than a
/// device button, so nothing here can translate it.
pub(super) const X11_BUTTON_CODES: [(u32, u32); 5] = [
    (1, 0x110), // BTN_LEFT
    (2, 0x112), // BTN_MIDDLE
    (3, 0x111), // BTN_RIGHT
    (8, 0x113), // BTN_SIDE
    (9, 0x114), // BTN_EXTRA
];

pub(super) fn note_pointer_button(held: &mut Vec<u32>, button: u32, state: ButtonState) {
    held.retain(|pressed| *pressed != button);
    if state == ButtonState::Pressed {
        held.push(button);
    }
}

/// Resolves X11 `_NET_WM_MOVERESIZE` button to the broker's libinput code space (refusing if no
/// buttons are held so moves always remain endable); Chromium sends 0 and drops its X grab, so
/// `named` is only a hint over `held`.
pub(super) fn x11_move_button(named: u32, held: &[u32]) -> Option<u32> {
    X11_BUTTON_CODES
        .iter()
        .find(|(number, _)| *number == named)
        .map(|(_, code)| *code)
        .filter(|code| held.contains(code))
        .or_else(|| held.last().copied())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingWindowStateRequest {
    /// Connection charged for this queued request: the window's client, its X server, or a taskbar
    /// acting on any window.
    pub(super) requester: ClientId,
    pub(super) window: u64,
    pub(super) request: WindowStateRequest,
}

impl PendingWindowStateRequest {
    /// True if `other` targets the same window and state axis; maximize and fullscreen are separate
    /// axes because unfullscreening returns to the remembered maximize state, with minimize as a
    /// third.
    pub(super) fn supersedes(&self, other: &Self) -> bool {
        fn axis(request: WindowStateRequest) -> u8 {
            match request {
                WindowStateRequest::Maximize | WindowStateRequest::Unmaximize => 0,
                WindowStateRequest::Fullscreen | WindowStateRequest::Unfullscreen => 1,
                WindowStateRequest::Minimize => 2,
            }
        }
        self.window == other.window && axis(self.request) == axis(other.request)
    }
}

#[cfg(test)]
mod clipboard_payload_tests {
    use super::*;
    fn capture(
        threshold: usize,
        create: impl FnMut() -> io::Result<File>,
    ) -> Result<Vec<(String, ClipboardPayload)>> {
        let (reader, writer) = clipboard_pipe().unwrap();
        File::from(writer).write_all(b"complete bytes").unwrap();
        read_clipboard_transfers_using(
            vec![("text/plain".into(), reader)],
            threshold,
            CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
            &seeddesk_wait::Flag::new().unwrap(),
            create,
        )
    }
    #[test]
    fn backup_selection_prefers_one_raster_and_text_and_excludes_marked_secrets() {
        let offered = [
            "application/x-gnumeric",
            "SAVE_TARGETS",
            "image/jpeg",
            "image/bmp",
            "image/png",
            "image/svg+xml",
            "text/plain",
            "text/plain;charset=utf-8",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            clipboard_backup_mime_types(&offered),
            ["image/svg+xml", "image/png", "text/plain;charset=utf-8"]
        );
        let mut secret = offered;
        secret.push("x-kde-passwordManagerHint".into());
        assert!(clipboard_backup_mime_types(&secret).is_empty());
    }

    #[test]
    fn steady_byte_progress_survives_two_seconds_but_a_silent_source_expires() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(root.path());
        clock.opt_in_watchdog(CLIPBOARD_CAPTURE);
        let mut progress =
            ClipboardCaptureProgress::new(CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT));
        for _ in 0..4 {
            clock.advance(Duration::from_secs(1));
            progress.received(8192);
        }
        assert!(!CLIPBOARD_CAPTURE.remaining(progress.deadline).is_zero());
        let deadline = progress.deadline;
        clock.advance(Duration::from_secs(1));
        progress.received(0);
        assert_eq!(
            progress.deadline, deadline,
            "EOF and interrupted/empty reads cannot refresh progress"
        );
        clock.advance(Duration::from_secs(1));
        assert!(CLIPBOARD_CAPTURE.remaining(progress.deadline).is_zero());
    }
    #[test]
    fn steady_progress_cannot_extend_the_automatic_backup_lifetime() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(root.path());
        clock.opt_in_watchdog(CLIPBOARD_CAPTURE);
        let mut progress =
            ClipboardCaptureProgress::new(CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT));
        for _ in 0..29 {
            clock.advance(Duration::from_secs(1));
            progress.received(1);
            assert!(!CLIPBOARD_CAPTURE.remaining(progress.deadline).is_zero());
        }
        clock.advance(Duration::from_secs(1));
        progress.received(1);
        assert!(CLIPBOARD_CAPTURE.remaining(progress.deadline).is_zero());
    }

    #[test]
    fn automatic_budgets_follow_allocated_capacity_and_last_reader_and_reject_overflow() {
        seeddesk_test_seal::seal_test!();
        assert_eq!(CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst), 0);
        assert_eq!(CLIPBOARD_BACKUP_SPOOL.load(Ordering::SeqCst), 0);
        let held = capture(1024, || panic!("small copy touched disk")).unwrap();
        let ClipboardPayload::Memory(bytes, Some(budget)) = &held[0].1 else {
            panic!("unaccounted memory")
        };
        assert_eq!(budget.memory, bytes.capacity());
        assert_eq!(
            CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst),
            bytes.capacity()
        );
        let reader = held[0].1.clone();
        drop(held);
        assert_ne!(CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst), 0);
        drop(reader);
        assert_eq!(CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst), 0);
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("spool");
        let held = capture(0, || anonymous_clipboard_file(&spool)).unwrap();
        let reader = held[0].1.clone();
        assert_eq!(CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst), 0);
        assert_eq!(
            CLIPBOARD_BACKUP_SPOOL.load(Ordering::SeqCst),
            b"complete bytes".len()
        );
        drop(held);
        assert_ne!(CLIPBOARD_BACKUP_SPOOL.load(Ordering::SeqCst), 0);
        drop(reader);
        assert_eq!(CLIPBOARD_BACKUP_SPOOL.load(Ordering::SeqCst), 0);
        let mut budget = ClipboardBudget::default();
        assert!(budget.memory(PRESERVED_CLIPBOARD_MEMORY_BYTES));
        assert!(!budget.memory(1));
        budget.spool(PRESERVED_CLIPBOARD_SPOOL_BYTES).unwrap();
        assert!(budget.spool(1).is_err());
        assert!(budget.spool(usize::MAX).is_err());
        drop(budget);
        assert_eq!(CLIPBOARD_BACKUP_MEMORY.load(Ordering::SeqCst), 0);
        assert_eq!(CLIPBOARD_BACKUP_SPOOL.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn free_space_admission_reports_storage_full_and_accepts_the_exact_available_space() {
        seeddesk_test_seal::seal_test!();
        require_clipboard_space(8, 8).unwrap();
        require_clipboard_space(0, 0).unwrap();
        let error = require_clipboard_space(7, 8).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(
            clipboard_preservation_failure_kind(&clipboard_storage_error(error)),
            ClipboardPreservationFailureKind::StorageFull
        );
    }

    #[test]
    fn a_failed_memory_reservation_reports_memory_unavailable_without_spill_storage() {
        seeddesk_test_seal::seal_test!();
        let mut bytes = Vec::new();
        let error = reserve_clipboard_memory(&mut bytes, usize::MAX).unwrap_err();
        assert_eq!(
            clipboard_preservation_failure_kind(&error),
            ClipboardPreservationFailureKind::MemoryUnavailable
        );
        assert_eq!(bytes.capacity(), 0);
    }

    #[test]
    fn ordinary_copies_touch_no_spill_storage_and_large_copies_are_unlinked() {
        let small = capture(1024, || panic!("ordinary copy touched disk")).unwrap();
        assert!(matches!(small[0].1, ClipboardPayload::Memory(..)));
        assert_eq!(small[0].1.prefix(1024).unwrap(), b"complete bytes");
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join("clipboard-spool");
        let large = capture(8, || anonymous_clipboard_file(&spool)).unwrap();
        let ClipboardPayload::File(file) = &large[0].1 else {
            panic!("large copy stayed in memory")
        };
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(&spool).unwrap().mode() & 0o777, 0o700);
        assert_eq!(file.file.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(file.file.metadata().unwrap().nlink(), 0);
        assert_ne!(
            unsafe { libc::fcntl(file.file.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert_eq!(fs::read_dir(&spool).unwrap().count(), 0);
        assert_eq!(large[0].1.prefix(1024).unwrap(), b"complete bytes");
        let weak = Arc::downgrade(file);
        drop(large);
        assert!(weak.upgrade().is_none());
    }
    #[test]
    fn aggregate_threshold_is_exact_and_empty_representations_are_retained() {
        let mut transfers = Vec::new();
        for (mime, bytes) in [
            ("first", &b"1234"[..]),
            ("empty", &b""[..]),
            ("second", &b"5678"[..]),
        ] {
            let (reader, writer) = clipboard_pipe().unwrap();
            File::from(writer).write_all(bytes).unwrap();
            transfers.push((mime.to_owned(), reader));
        }
        let held = read_clipboard_transfers_using(
            transfers,
            8,
            CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
            &seeddesk_wait::Flag::new().unwrap(),
            || panic!("exact threshold must stay in memory"),
        )
        .unwrap();
        assert!(held
            .iter()
            .all(|(_, payload)| matches!(payload, ClipboardPayload::Memory(..))));
        assert_eq!(
            held.iter()
                .map(|(_, payload)| payload.prefix(10).unwrap())
                .collect::<Vec<_>>(),
            [b"1234".to_vec(), Vec::new(), b"5678".to_vec()]
        );
        let mut transfers = Vec::new();
        for (mime, bytes) in [("first", &b"1234"[..]), ("second", &b"56789"[..])] {
            let (reader, writer) = clipboard_pipe().unwrap();
            File::from(writer).write_all(bytes).unwrap();
            transfers.push((mime.to_owned(), reader));
        }
        let directory = tempfile::tempdir().unwrap();
        let spool = directory.path().join("clipboard-spool");
        let mut opened = 0;
        let held = read_clipboard_transfers_using(
            transfers,
            8,
            CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
            &seeddesk_wait::Flag::new().unwrap(),
            || {
                opened += 1;
                anonymous_clipboard_file(&spool)
            },
        )
        .unwrap();
        assert_eq!(opened, 2);
        assert_eq!(held[0].1.prefix(10).unwrap(), b"1234");
        assert_eq!(held[1].1.prefix(10).unwrap(), b"56789");
        assert!(held
            .iter()
            .all(|(_, payload)| matches!(payload, ClipboardPayload::File(_))));
    }
    #[test]
    fn allocation_and_write_failures_never_publish_a_partial_copy() {
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::OutOfMemory,
            io::ErrorKind::StorageFull,
        ] {
            let error =
                capture(8, || Err(io::Error::new(kind, "injected storage refusal"))).unwrap_err();
            assert_eq!(
                clipboard_preservation_failure_kind(&error),
                if kind == io::ErrorKind::StorageFull {
                    ClipboardPreservationFailureKind::StorageFull
                } else {
                    ClipboardPreservationFailureKind::StorageUnavailable
                }
            );
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("read-only");
        seeddesk_atomic_file::write(&path, b"unchanged").unwrap();
        assert!(capture(8, || File::open(&path)).is_err());
        assert_eq!(fs::read(path).unwrap(), b"unchanged");
        let (reader, _writer) = clipboard_pipe().unwrap();
        let cancel = seeddesk_wait::Flag::new().unwrap();
        cancel.raise();
        assert!(read_clipboard_transfers_using(
            vec![("text/plain".into(), reader)],
            8,
            CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
            &cancel,
            || panic!("cancelled copy allocated storage")
        )
        .is_err());
    }
    #[test]
    fn file_readers_have_independent_offsets_and_last_reader_owns_cleanup() {
        use std::io::{Seek, SeekFrom};
        let directory = tempfile::tempdir().unwrap();
        let spool = directory.path().join("clipboard-spool");
        let captured = capture(8, || anonymous_clipboard_file(&spool)).unwrap();
        let payload = Arc::new(captured.into_iter().next().unwrap().1);
        let ClipboardPayload::File(file) = &*payload else {
            panic!("not spilled")
        };
        let weak = Arc::downgrade(file);
        file.file
            .try_clone()
            .unwrap()
            .seek(SeekFrom::Start(9))
            .unwrap();
        let first = payload.clone();
        let second = payload.clone();
        let first = thread::spawn(move || first.prefix(1024).unwrap());
        let second = thread::spawn(move || {
            let mut part = [0; 5];
            assert_eq!(second.read_at(9, &mut part).unwrap(), 5);
            part
        });
        drop(payload);
        assert_eq!(first.join().unwrap(), b"complete bytes");
        assert_eq!(second.join().unwrap(), *b"bytes");
        assert!(weak.upgrade().is_none());
    }
}
