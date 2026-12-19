//! One Wayland data device for clipboard plus shared non-blocking bounded-per-turn pipe transfers
//! (`Clipboard::poll`) with any drag device; test windows without a compositor use
//! `Clipboard::in_process` with the same pipe-chunking.
//! `Want::content` uses fixed-size pieces (`ContentBytes`) and off-thread prep
//! (`PreparedContent`/`intend_copy`); field pastes cancel on field activity while
//! `paste_for_window` persists until arrival or replacement.

use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsFd, OwnedFd},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub use smithay_client_toolkit::reexports::client as wayland;
use wayland::{
    backend::ObjectId,
    globals::GlobalList,
    protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_seat},
    Dispatch, Proxy, QueueHandle,
};

/// The most a field's paste may bring in.
pub const MAX_BYTES: usize = 256 * 1024;
/// The existing bounded picture-paste preset. Copy publication has no payload
/// quota; document consumers can request [`Want::unbounded`] when pasting.
pub const MAX_PICTURE_BYTES: usize = 64 * 1024 * 1024;
/// The most a list of files may be, pasted or dropped. Thousands of ordinary
/// paths fit inside it, and a source that never stops writing does not.
pub const MAX_FILE_LIST_BYTES: usize = 1024 * 1024;
/// Max bytes written or read per transfer per window-loop turn; a full or empty pipe ends the turn
/// early so the window never blocks.
const PER_TURN: usize = 1024 * 1024;
/// How much a paste's pipe holds. A turn of the window's loop then finds a
/// large paste's next turn's worth already waiting, where a pipe's ordinary
/// size would hand a picture over a sixteenth as fast.
const PIPE_BYTES: usize = PER_TURN;
/// Ten seconds without writing or receiving bytes. Progress restarts the deadline.
const DEADLINE: Duration = Duration::from_secs(10);
/// How many forms one offer's list is read up to, and how long a name in it
/// may be. Every real program offers a handful of short names; a list longer
/// than this is not something any paste chooses from.
const MAX_OFFERED: usize = 64;
const MAX_FORMAT_NAME: usize = 256;
/// How many transfers out of this window may be under way at once. The
/// desktop reads every form of each copy, so one copy is up to four of them.
const MAX_WRITING: usize = 8;
const MIME: &str = "text/plain;charset=utf-8";
/// The ordinary text formats, in preference order: what copying text offers.
/// An app copying text through a data device of its own offers exactly these,
/// never the picture reading a text-only field accepts when no text is offered.
pub const TYPES: [&str; 3] = [MIME, "text/plain", "UTF8_STRING"];
/// What a copied picture is offered as: the one form every program on this
/// desktop that takes a picture accepts.
pub const PICTURE: &str = "image/png";
/// What pasting a picture reads, best first: the standard name, and the older
/// one some programs still offer it under.
pub const PICTURE_TYPES: [&str; 2] = [PICTURE, "image/x-png"];
/// How much one piece of content ([`ContentBytes`]) holds while it arrives.
/// Each piece is reserved whole before any of it is written, so taking in
/// more never moves what has already arrived.
pub const CONTENT_PIECE: usize = 64 * 1024;

/// What one paste takes: the forms it reads, best first, and the most it
/// reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Want {
    pub(crate) formats: &'static [&'static str],
    pub(crate) limit: Option<usize>,
    /// Whether this is the person's own content, kept in pieces as it
    /// arrives ([`Want::content`]).
    pub(crate) content: bool,
}

impl Want {
    /// What a field reads: natural text first, then text read from a copied
    /// picture, up to [`MAX_BYTES`].
    pub const TEXT: Self = Self::new(&seeddesk_ui::clipboard::TEXT_PASTE_MIME_TYPES, MAX_BYTES);
    /// Whole document or terminal text, bounded only by available memory.
    /// Text is preferred over text read from a copied picture.
    pub const LARGE_TEXT: Self = Self {
        formats: &seeddesk_ui::clipboard::TEXT_PASTE_MIME_TYPES,
        limit: None,
        content: false,
    };

    pub const fn new(formats: &'static [&'static str], limit: usize) -> Self {
        Self {
            formats,
            limit: Some(limit),
            content: false,
        }
    }

    pub const fn unbounded(formats: &'static [&'static str]) -> Self {
        Self {
            formats,
            limit: None,
            content: false,
        }
    }

    /// Unbounded content stored in fixed-size pieces and returned via `Received::into_content`
    /// (`Received::bytes` stays empty).
    /// Refused only on allocation/representation failure (`TooLong`) or unavailable
    /// transfer/cleanup capacity (`Unreadable`), never a fixed byte limit.
    pub const fn content(formats: &'static [&'static str]) -> Self {
        Self {
            formats,
            limit: None,
            content: true,
        }
    }

    /// Whether this paste refuses what is longer than a fixed number of bytes.
    /// Without a bound, [`PasteFailure::TooLong`] means memory ran out.
    pub const fn is_bounded(&self) -> bool {
        self.limit.is_some()
    }

    pub const fn is_content(&self) -> bool {
        self.content
    }

    pub const fn formats(&self) -> &'static [&'static str] {
        self.formats
    }

    /// The best of this paste's forms that `offered` holds, if any. A drop is
    /// accepted under this form, and read in it.
    pub fn choose(&self, offered: &[String]) -> Option<&'static str> {
        self.formats
            .iter()
            .find(|wanted| offered.iter().any(|mime| mime == **wanted))
            .copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteFailure {
    /// What is on the clipboard is in no form the paste takes: a picture
    /// where text was wanted, say, or bytes that are not text where only text
    /// will do.
    Unsuitable,
    /// The program holding the clipboard did not hand it over whole.
    Unreadable,
    /// What is on the clipboard is longer than the paste takes, or than memory can hold.
    /// A paste without a bound ([`Want::is_bounded`]) is refused only when
    /// there was not enough memory to hold it.
    TooLong,
}

/// There was not enough memory for what was asked: an allocation was refused,
/// or the size it needed cannot even be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfMemory;

/// Shared transfer storage. Prepared content keeps its already allocated
/// vector; only a fixed-size Arc header is allocated when sharing it. Legacy
/// byte-slice callers retain their original storage and public API.
#[derive(Clone)]
pub(crate) enum Payload {
    Bytes(Arc<[u8]>),
    Content(Arc<PreparedBundle>, usize),
}

impl std::ops::Deref for Payload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Content(bundle, index) => &bundle.pieces[*index],
        }
    }
}

impl From<Arc<[u8]>> for Payload {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<u8>> for Payload {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes.into())
    }
}

impl From<&[u8]> for Payload {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.into())
    }
}

impl Payload {
    /// Compatibility snapshot for callers of the in-process test clipboard.
    /// Real transfer readers clone the handle without copying content.
    fn legacy_snapshot(&self) -> Arc<[u8]> {
        match self {
            Self::Bytes(bytes) => Arc::clone(bytes),
            Self::Content(bundle, index) => Arc::from(bundle.pieces[*index].as_slice()),
        }
    }
}

/// A cloneable transfer handle. Prepared handles retain their original byte
/// allocation and admitted cleanup custody through the last source or writer.
/// Cloning and handing one to [`Clipboard::hand_over_shared`] never copy bytes.
#[derive(Clone)]
pub struct SharedPayload(pub(crate) Payload);

impl std::ops::Deref for SharedPayload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for SharedPayload {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl From<Vec<u8>> for SharedPayload {
    /// Legacy storage conversion. Prepare large content off the window thread
    /// with [`PreparedContent::prepare`] instead.
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes.into())
    }
}

impl std::fmt::Debug for SharedPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedPayload")
            .field("length", &self.len())
            .finish_non_exhaustive()
    }
}

/// Transport reads, prepared sources and raw file-list jobs share eight
/// cleanup reservations, held through actual resource wiping and deallocation.
#[derive(Clone)]
pub(crate) struct ContentAdmission(Arc<std::sync::atomic::AtomicUsize>);

impl Default for ContentAdmission {
    fn default() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        {
            // A fixture's windows/workers use the same eight-slot mechanism;
            // unrelated concurrently running fixtures have independent owners.
            thread_local! {
                static ACTIVE: Arc<std::sync::atomic::AtomicUsize> = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            }
            ACTIVE.with(|active| Self(Arc::clone(active)))
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            static ACTIVE: std::sync::OnceLock<Arc<std::sync::atomic::AtomicUsize>> =
                std::sync::OnceLock::new();
            Self(Arc::clone(ACTIVE.get_or_init(|| {
                Arc::new(std::sync::atomic::AtomicUsize::new(0))
            })))
        }
    }
}

impl ContentAdmission {
    const LIMIT: usize = 8;

    // In-process clipboards and scripted X11 fixtures have independent owners.
    pub(crate) fn isolated() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicUsize::new(0)))
    }

    fn reserve(&self, ready: crate::retirement::Ready) -> Result<ContentPermit, PasteFailure> {
        use std::sync::atomic::Ordering;
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < Self::LIMIT).then(|| active + 1)
            })
            .map_err(|_| PasteFailure::Unreadable)?;
        Ok(ContentPermit {
            active: Arc::clone(&self.0),
            ready,
            #[cfg(test)]
            observed: std::sync::Mutex::new(None),
        })
    }
}

struct ContentPermit {
    active: Arc<std::sync::atomic::AtomicUsize>,
    ready: crate::retirement::Ready,
    #[cfg(test)]
    observed: std::sync::Mutex<Option<std::sync::mpsc::Sender<CleanupObservation>>>,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct CleanupObservation {
    pub(crate) length: usize,
    pub(crate) zeroed: bool,
    pub(crate) thread: std::thread::ThreadId,
}

impl Drop for ContentPermit {
    fn drop(&mut self) {
        self.active
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Non-cloneable `Send` cleanup custody token acquired before building or exporting a raw file list
/// and kept across worker-start failure, supersession, and delivery.
/// `retire` releases abandoned ownership on the shared cleanup worker and never drops the resource
/// on the caller.
#[must_use]
pub struct ContentRetirement(ContentPermit);

impl ContentRetirement {
    /// Reserve a started cleanup worker and one of its eight content slots.
    /// No resource has been accepted on refusal. A caller must refuse before
    /// constructing/exporting its raw list; an existing selection stays intact.
    pub fn acquire() -> Option<Self> {
        Self::acquire_on(&ContentAdmission::default(), crate::retirement::ready())
    }

    fn acquire_on(
        admission: &ContentAdmission,
        ready: Option<crate::retirement::Ready>,
    ) -> Option<Self> {
        admission.reserve(ready?).ok().map(Self)
    }

    /// Hand `value` and this slot to the retained cleanup worker; capacity returns only after
    /// `value` is destroyed. Moving an unused token or dropping an empty one never waits.
    pub fn retire<T: Send + 'static>(self, value: T) {
        struct Retired<T> {
            // Field order keeps capacity occupied through the resource's Drop.
            _value: T,
            _permit: ContentPermit,
        }
        let ready = self.0.ready.clone();
        ready.retire(Retired {
            _value: value,
            _permit: self.0,
        });
    }

    /// Share this already acquired reservation among a fixed number of
    /// related owners, without acquiring another content slot. Each owner
    /// must keep its alias until its resource is destroyed or retired.
    pub fn into_shared(self) -> SharedContentRetirement {
        SharedContentRetirement(Arc::new(self.0))
    }
}

impl std::fmt::Debug for ContentRetirement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContentRetirement")
            .finish_non_exhaustive()
    }
}

/// Shared cleanup custody bounding admitted raw-list groups rather than bytes; cloning keeps the
/// same slot and worker, and capacity returns only after the last alias and all retired values
/// drop.
#[derive(Clone)]
#[must_use]
pub struct SharedContentRetirement(Arc<ContentPermit>);

impl SharedContentRetirement {
    /// Move this alias and `value` to the retained cleanup worker. Other
    /// aliases may keep their related resources until they too are retired.
    pub fn retire<T: Send + 'static>(self, value: T) {
        struct Retired<T> {
            // Keep the reservation through the resource's actual destruction.
            _value: T,
            _permit: Arc<ContentPermit>,
        }
        let ready = self.0.ready.clone();
        ready.retire(Retired {
            _value: value,
            _permit: self.0,
        });
    }
}

impl std::fmt::Debug for SharedContentRetirement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedContentRetirement")
            .finish_non_exhaustive()
    }
}

struct ContentCleanup {
    pieces: Vec<Vec<u8>>,
    // Declared last, so the permit is released after wiping and freeing pieces.
    _permit: ContentPermit,
}

impl Drop for ContentCleanup {
    fn drop(&mut self) {
        for piece in &mut self.pieces {
            seeddesk_private_text::zero_bytes(piece);
        }
        #[cfg(test)]
        if let Some(observed) = &*self
            ._permit
            .observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            // Observe live allocations after wiping, never freed memory.
            let _ = observed.send(CleanupObservation {
                length: self.pieces.iter().map(Vec::len).sum(),
                zeroed: self.pieces.iter().flatten().all(|byte| *byte == 0),
                thread: std::thread::current().id(),
            });
        }
    }
}

pub(crate) struct PreparedBundle {
    pieces: Vec<Vec<u8>>,
    permit: Option<ContentPermit>,
}

impl Drop for PreparedBundle {
    fn drop(&mut self) {
        if let Some(permit) = self.permit.take() {
            let ready = permit.ready.clone();
            ready.retire(ContentCleanup {
                pieces: std::mem::take(&mut self.pieces),
                _permit: permit,
            });
        }
    }
}

/// Content stored in pre-reserved `CONTENT_PIECE` chunks so growth never copies earlier bytes
/// (`from_vec` wraps a single vector); flatten off the window thread with `try_contiguous`.
/// Transport instances reserve the cleanup worker before the first byte and wipe/free pieces on it,
/// whereas `new`/`from_vec` wipe on their owner.
#[derive(Default)]
pub struct ContentBytes {
    pieces: Vec<Vec<u8>>,
    length: usize,
    retirement: Option<ContentPermit>,
}

impl ContentBytes {
    pub const fn new() -> Self {
        Self {
            pieces: Vec::new(),
            length: 0,
            retirement: None,
        }
    }

    pub(crate) fn transport(admission: &ContentAdmission) -> Result<Self, PasteFailure> {
        // Establish the cleanup worker and reserve capacity before the first
        // byte. Unavailable cleanup is an operational read refusal, not OOM.
        Self::transport_on(admission, crate::retirement::ready())
    }

    fn transport_on(
        admission: &ContentAdmission,
        ready: Option<crate::retirement::Ready>,
    ) -> Result<Self, PasteFailure> {
        let ready = ready.ok_or(PasteFailure::Unreadable)?;
        Ok(Self {
            pieces: Vec::new(),
            length: 0,
            retirement: Some(admission.reserve(ready)?),
        })
    }

    #[cfg(test)]
    pub(crate) fn observe_cleanup_for_test(
        &mut self,
    ) -> std::sync::mpsc::Receiver<CleanupObservation> {
        let (sent, received) = std::sync::mpsc::channel();
        *self
            .retirement
            .as_mut()
            .expect("transport cleanup reservation")
            .observed
            .get_mut()
            .unwrap() = Some(sent);
        received
    }

    /// `bytes` as one piece, without copying them.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            return Self::new();
        }
        Self {
            length: bytes.len(),
            pieces: vec![bytes],
            retirement: None,
        }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn pieces(&self) -> impl Iterator<Item = &[u8]> + '_ {
        self.pieces.iter().map(Vec::as_slice)
    }

    /// Keep `bytes` after what is already here, in pieces reserved before
    /// they are written. On failure nothing of `bytes` is kept beyond what
    /// already fitted, and the caller gives the whole content up.
    pub fn try_append(&mut self, mut bytes: &[u8]) -> Result<(), OutOfMemory> {
        self.length.checked_add(bytes.len()).ok_or(OutOfMemory)?;
        while !bytes.is_empty() {
            if self.pieces.last().is_none_or(|piece| {
                piece.len() >= CONTENT_PIECE || piece.capacity() < CONTENT_PIECE
            }) {
                self.pieces.try_reserve(1).map_err(|_| OutOfMemory)?;
                let mut piece = Vec::new();
                piece
                    .try_reserve_exact(CONTENT_PIECE)
                    .map_err(|_| OutOfMemory)?;
                self.pieces.push(piece);
            }
            let piece = self.pieces.last_mut().expect("a piece with room");
            let (now, rest) = bytes.split_at((CONTENT_PIECE - piece.len()).min(bytes.len()));
            // Within the piece's reserved room: nothing already kept moves.
            piece.extend_from_slice(now);
            self.length += now.len();
            bytes = rest;
        }
        Ok(())
    }

    /// Every byte in one place, for reading where a pause costs the window
    /// nothing: the copy is as large as the content. Content that is already
    /// one piece is handed over as it is.
    pub fn try_contiguous(mut self) -> Result<Contiguous, OutOfMemory> {
        if self.pieces.len() <= 1 {
            return Ok(Contiguous {
                bytes: self.pieces.pop().unwrap_or_default(),
                retirement: self.retirement.take(),
            });
        }
        let mut whole = Vec::new();
        whole
            .try_reserve_exact(self.length)
            .map_err(|_| OutOfMemory)?;
        for piece in &self.pieces {
            whole.extend_from_slice(piece);
        }
        // This method runs on the content worker: Self's original pieces
        // wipe here, while the same reservation follows the final allocation.
        Ok(Contiguous {
            bytes: whole,
            retirement: self.retirement.take(),
        })
    }

    pub(crate) fn wipe(&mut self) {
        if let Some(permit) = self.retirement.take() {
            if self.pieces.is_empty() {
                return;
            }
            let ready = permit.ready.clone();
            let cleanup = ContentCleanup {
                pieces: std::mem::take(&mut self.pieces),
                _permit: permit,
            };
            self.length = 0;
            ready.retire(cleanup);
            return;
        }
        for piece in &mut self.pieces {
            seeddesk_private_text::zero_bytes(piece);
        }
    }
}

impl Drop for ContentBytes {
    fn drop(&mut self) {
        self.wipe();
    }
}

impl PartialEq for ContentBytes {
    fn eq(&self, other: &Self) -> bool {
        self.length == other.length && self.pieces().flatten().eq(other.pieces().flatten())
    }
}
impl Eq for ContentBytes {}

impl std::fmt::Debug for ContentBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContentBytes")
            .field("length", &self.length)
            .field("pieces", &self.pieces.len())
            .finish()
    }
}

/// Content in one place ([`ContentBytes::try_contiguous`]), wiped when it is
/// dropped.
pub struct Contiguous {
    bytes: Vec<u8>,
    retirement: Option<ContentPermit>,
}

impl std::ops::Deref for Contiguous {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Contiguous {
    fn drop(&mut self) {
        if let Some(permit) = self.retirement.take() {
            let ready = permit.ready.clone();
            ready.retire(ContentCleanup {
                pieces: vec![std::mem::take(&mut self.bytes)],
                _permit: permit,
            });
        } else {
            seeddesk_private_text::zero_bytes(&mut self.bytes);
        }
    }
}

/// Which selection a paste was read from, kept apart from what it brought:
/// all [`Clipboard::clear_receipt`] needs to take exactly that selection off
/// the clipboard once using it used it up. A drop's names no selection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionReceipt(Option<Selection>);

/// Result of a `Want::content` paste or drop: the primary format/content, companion formats read
/// from the same selection, and the `SelectionReceipt`.
pub struct ContentReceived {
    pub format: &'static str,
    pub content: ContentBytes,
    pub companions: Vec<(&'static str, ContentBytes)>,
    pub receipt: SelectionReceipt,
}

impl ContentReceived {
    /// What a drop or paste brought, as a window's tests hand it over.
    pub fn new(format: &'static str, content: ContentBytes) -> Self {
        Self {
            format,
            content,
            companions: Vec::new(),
            receipt: SelectionReceipt::default(),
        }
    }

    pub fn companion(&self, format: &str) -> Option<&ContentBytes> {
        self.companions
            .iter()
            .find(|(read, _)| *read == format)
            .map(|(_, content)| content)
    }
}

impl std::fmt::Debug for ContentReceived {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContentReceived")
            .field("format", &self.format)
            .field("content", &self.content)
            .field("companions", &self.companions.len())
            .field("receipt", &self.receipt)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareFailure {
    /// Nothing in it, or a form whose name cannot be offered: what
    /// [`Clipboard::copy_as`] refuses too.
    Unofferable,
    OutOfMemory,
    /// The cleanup worker or all of its content reservations are unavailable.
    /// The existing clipboard is left unchanged; a later copy may retry.
    Unavailable,
}

/// Off-thread copy payloads pre-packed into shared storage, deduplicating identical-byte formats
/// onto one allocation so `Clipboard::offer_prepared` moves handles only.
pub struct PreparedContent {
    payloads: Vec<(&'static str, Payload)>,
}

impl PreparedContent {
    /// Prepare `payloads`, one for each form, best first. Each payload's
    /// unique byte vectors move into shared storage without copying; duplicate
    /// vectors are wiped after reusing an earlier handle.
    pub fn prepare(payloads: Vec<(&'static str, Vec<u8>)>) -> Result<Self, PrepareFailure> {
        Self::prepare_on(
            payloads,
            &ContentAdmission::default(),
            crate::retirement::ready(),
        )
    }

    /// Prepare nonempty `text` in each of the ordinary text formats
    /// [`Clipboard::copy`] offers it in. Its bytes move into one shared
    /// storage without copying, and every form hands over that storage.
    pub fn prepare_text(text: String) -> Result<Self, PrepareFailure> {
        if !copyable(&text) {
            return Err(PrepareFailure::Unofferable);
        }
        let ready = crate::retirement::ready().ok_or(PrepareFailure::Unavailable)?;
        let permit = ContentAdmission::default()
            .reserve(ready)
            .map_err(|_| PrepareFailure::Unavailable)?;
        let mut formats = Vec::new();
        formats
            .try_reserve_exact(TYPES.len())
            .map_err(|_| PrepareFailure::OutOfMemory)?;
        formats.extend(TYPES.iter().map(|format| (*format, 0)));
        Self::bundled(formats, vec![text.into_bytes()], permit)
    }

    fn prepare_on(
        payloads: Vec<(&'static str, Vec<u8>)>,
        admission: &ContentAdmission,
        ready: Option<crate::retirement::Ready>,
    ) -> Result<Self, PrepareFailure> {
        if !offerable(&payloads) {
            return Err(PrepareFailure::Unofferable);
        }
        let ready = ready.ok_or(PrepareFailure::Unavailable)?;
        let permit = admission
            .reserve(ready)
            .map_err(|_| PrepareFailure::Unavailable)?;
        let mut pieces: Vec<Vec<u8>> = Vec::new();
        let mut formats = Vec::new();
        formats
            .try_reserve_exact(payloads.len())
            .map_err(|_| PrepareFailure::OutOfMemory)?;
        pieces
            .try_reserve_exact(payloads.len())
            .map_err(|_| PrepareFailure::OutOfMemory)?;
        for (format, mut bytes) in payloads {
            let index = match pieces.iter().position(|earlier| earlier[..] == bytes[..]) {
                Some(index) => {
                    seeddesk_private_text::zero_bytes(&mut bytes);
                    index
                }
                None => {
                    let index = pieces.len();
                    pieces.push(bytes);
                    index
                }
            };
            formats.push((format, index));
        }
        Self::bundled(formats, pieces, permit)
    }

    /// One shared storage holding `pieces`, and each form in `formats`
    /// handing over the piece its index names.
    fn bundled(
        formats: Vec<(&'static str, usize)>,
        pieces: Vec<Vec<u8>>,
        permit: ContentPermit,
    ) -> Result<Self, PrepareFailure> {
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(formats.len())
            .map_err(|_| PrepareFailure::OutOfMemory)?;
        let bundle = Arc::new(PreparedBundle {
            pieces,
            permit: Some(permit),
        });
        for (format, index) in formats {
            prepared.push((format, Payload::Content(Arc::clone(&bundle), index)));
        }
        Ok(Self { payloads: prepared })
    }

    pub fn formats(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.payloads.iter().map(|(format, _)| *format)
    }

    pub fn payload(&self, format: &str) -> Option<&[u8]> {
        self.payloads
            .iter()
            .find(|(offered, _)| *offered == format)
            .map(|(_, bytes)| &bytes[..])
    }

    /// Move the prepared forms into another transport source, in their
    /// original order. Only shared handles move; every handle retains the
    /// same cleanup reservation until the last source or writer releases it.
    pub fn into_shared_payloads(self) -> impl Iterator<Item = (&'static str, SharedPayload)> {
        self.payloads
            .into_iter()
            .map(|(format, bytes)| (format, SharedPayload(bytes)))
    }

    #[cfg(test)]
    pub(crate) fn observe_cleanup_for_test(&self) -> std::sync::mpsc::Receiver<CleanupObservation> {
        let Payload::Content(bundle, _) = &self.payloads[0].1 else {
            unreachable!("prepared storage")
        };
        let (sent, observed) = std::sync::mpsc::channel();
        *bundle.permit.as_ref().unwrap().observed.lock().unwrap() = Some(sent);
        observed
    }
}

impl std::fmt::Debug for PreparedContent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_list()
            .entries(
                self.payloads
                    .iter()
                    .map(|(format, bytes)| (*format, bytes.len())),
            )
            .finish()
    }
}

/// In-flight copy bound to an input serial so delayed offering claims nothing for a newer input;
/// superseded by any later copy or newer incoming selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyIntent {
    serial: u32,
    copy: u64,
    /// The selection the clipboard held when the copy began, where the
    /// clipboard can tell one selection from another.
    selection: Option<Selection>,
    clipboard: Arc<()>,
}

#[derive(PartialEq, Eq)]
pub struct Received {
    pub format: &'static str,
    pub bytes: Vec<u8>,
    /// The selection it was read from, which [`Clipboard::clear`] takes off
    /// the clipboard only while it is still there. Nothing for a drop.
    pub(crate) selection: Option<Selection>,
    pub(crate) companions: Vec<Received>,
    /// What a [`Want::content`] read kept in pieces, in place of `bytes`.
    pub(crate) content: Option<ContentBytes>,
}

impl std::fmt::Debug for Received {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Received")
            .field("format", &self.format)
            .field("bytes", &"<redacted>")
            .field("selection", &self.selection)
            .field("companions", &self.companions.len())
            .field("content", &self.content)
            .finish()
    }
}

/// Clear retained transport scratch on every exit, including error/cancel.
/// Successful ownership transfers take the allocation out without copying.
pub(crate) struct ReadScratch<T: AsMut<[u8]>>(pub(crate) T);
impl<T: AsMut<[u8]>> Drop for ReadScratch<T> {
    fn drop(&mut self) {
        seeddesk_private_text::zero_bytes(self.0.as_mut());
    }
}
impl<T: AsMut<[u8]>> std::ops::Deref for ReadScratch<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: AsMut<[u8]>> std::ops::DerefMut for ReadScratch<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
impl ReadScratch<Vec<u8>> {
    pub(crate) fn into_bytes(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

pub(crate) fn wipe_received(received: &mut Received) {
    seeddesk_private_text::zero_bytes(&mut received.bytes);
    if let Some(content) = &mut received.content {
        content.wipe();
    }
    for companion in &mut received.companions {
        wipe_received(companion);
    }
    #[cfg(test)]
    tests::observe_wiped(received);
}
fn discard_received(result: &mut Option<Result<Received, PasteFailure>>) {
    if let Some(Ok(received)) = result.as_mut() {
        wipe_received(received);
    }
    *result = None;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    Offer(ObjectId),
    /// The copy a clipboard kept in this process holds, by its number.
    Held(u64),
    X11(crate::x11_selection::Identity),
}

#[derive(Default)]
struct InProcess {
    /// What is on the clipboard — one payload for each form it is offered
    /// in — and which copy that was.
    held: Option<(u64, Vec<(String, Payload)>)>,
    copies: u64,
}

impl InProcess {
    fn hold(&mut self, payloads: Vec<(String, Payload)>) {
        self.copies += 1;
        self.held = Some((self.copies, payloads));
    }

    fn offered(&self) -> Vec<String> {
        self.held.as_ref().map_or_else(Vec::new, |(_, payloads)| {
            payloads.iter().map(|(format, _)| format.clone()).collect()
        })
    }

    fn payload(&self, format: &str) -> Option<(u64, Payload)> {
        let (copy, payloads) = self.held.as_ref()?;
        payloads
            .iter()
            .find(|(offered, _)| offered == format)
            .map(|(_, bytes)| (*copy, bytes.clone()))
    }
}

impl Received {
    pub fn new(format: &'static str, bytes: Vec<u8>) -> Self {
        Self {
            format,
            bytes,
            selection: None,
            companions: Vec::new(),
            content: None,
        }
    }

    /// Whether this arrived in pieces, as a [`Want::content`] read does. Its
    /// [`Received::bytes`] are then empty: read it with
    /// [`Received::into_content`].
    pub fn is_content(&self) -> bool {
        self.content.is_some()
    }

    pub fn receipt(&self) -> SelectionReceipt {
        SelectionReceipt(self.selection.clone())
    }

    /// What arrived, as content: the pieces a [`Want::content`] read kept, or
    /// these bytes as one piece without copying them, with each companion
    /// form beside it and the receipt of the selection it was read from.
    pub fn into_content(self) -> ContentReceived {
        let Self {
            format,
            mut bytes,
            selection,
            companions,
            content,
        } = self;
        let content = match content {
            Some(content) => {
                seeddesk_private_text::zero_bytes(&mut bytes);
                content
            }
            None => ContentBytes::from_vec(bytes),
        };
        let companions = companions
            .into_iter()
            .map(|companion| {
                let companion = companion.into_content();
                (companion.format, companion.content)
            })
            .collect();
        ContentReceived {
            format,
            content,
            companions,
            receipt: SelectionReceipt(selection),
        }
    }

    /// Optional metadata from the same selection; a failed offered companion fails the whole paste,
    /// and [`Want::content`] companions must be read via [`Received::into_content`].
    pub fn companion(&self, format: &str) -> Option<&[u8]> {
        self.companions
            .iter()
            .find(|part| part.format == format)
            .map(|part| part.bytes.as_slice())
    }

    /// The text that arrived, or [`PasteFailure::Unsuitable`] when the bytes
    /// are not valid UTF-8: a document that edits text refuses what is not
    /// text rather than guess at it.
    pub fn into_text(mut self) -> Result<String, PasteFailure> {
        for companion in &mut self.companions {
            wipe_received(companion);
        }
        String::from_utf8(self.bytes).map_err(|error| {
            let mut bytes = error.into_bytes();
            seeddesk_private_text::zero_bytes(&mut bytes);
            PasteFailure::Unsuitable
        })
    }

    /// The text that arrived, with every byte that is not valid UTF-8 written
    /// as the replacement character: to a terminal whatever is on the
    /// clipboard is text, and one bad byte must not stop the paste.
    pub fn into_repaired_text(mut self) -> String {
        for companion in &mut self.companions {
            wipe_received(companion);
        }
        match String::from_utf8(self.bytes) {
            Ok(text) => text,
            Err(error) => {
                let bytes = ReadScratch(error.into_bytes());
                String::from_utf8_lossy(&bytes).into_owned()
            }
        }
    }
}

#[derive(Default)]
pub struct OfferData(Mutex<Vec<String>>);
/// What one copy hands over: one payload for each form it is offered in. A
/// form whose payload is the same bytes as another's — text's three names —
/// shares them.
pub struct SourceData(Vec<(&'static str, Payload)>);
pub struct ManagerData;
pub struct DeviceData;

impl SourceData {
    fn payload(&self, mime: &str) -> Option<&Payload> {
        self.0
            .iter()
            .find(|(format, _)| *format == mime)
            .map(|(_, bytes)| bytes)
    }
}

impl OfferData {
    fn offered(&self, mime: String) {
        let mut types = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if types.len() < MAX_OFFERED && mime.len() <= MAX_FORMAT_NAME && !types.contains(&mime) {
            types.push(mime);
        }
    }

    fn types(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

pub(crate) fn append(
    bytes: &mut Vec<u8>,
    chunk: &[u8],
    limit: Option<usize>,
) -> Result<(), PasteFailure> {
    let length = bytes
        .len()
        .checked_add(chunk.len())
        .ok_or(PasteFailure::TooLong)?;
    if limit.is_some_and(|limit| length > limit) {
        return Err(PasteFailure::TooLong);
    }
    seeddesk_private_text::try_extend_bytes(bytes, chunk).map_err(|_| PasteFailure::TooLong)
}

struct Reading {
    pipe: File,
    bytes: Vec<u8>,
    started: Instant,
    #[cfg(test)]
    refuse_allocation: bool,
    limit: Option<usize>,
    /// The pieces a [`Want::content`] read keeps in place of `bytes`.
    content: Option<ContentBytes>,
}

enum Arrival {
    Waiting,
    Arrived(Vec<u8>),
    Content(ContentBytes),
    Failed(PasteFailure),
}

impl Reading {
    fn new(pipe: impl Into<File>, limit: Option<usize>) -> Self {
        Self {
            pipe: pipe.into(),
            bytes: Vec::new(),
            started: seeddesk_ui::clock::behaviour(),
            #[cfg(test)]
            refuse_allocation: false,
            limit,
            content: None,
        }
    }

    fn content_mode(
        mut self,
        want: Want,
        admission: &ContentAdmission,
    ) -> Result<Self, PasteFailure> {
        if want.content {
            self.content = Some(ContentBytes::transport(admission)?);
        }
        Ok(self)
    }

    fn store(&mut self, chunk: &[u8]) -> Result<(), PasteFailure> {
        match &mut self.content {
            Some(content) => content
                .try_append(chunk)
                .map_err(|OutOfMemory| PasteFailure::TooLong),
            None => append(&mut self.bytes, chunk, self.limit),
        }
    }

    fn arrived(&mut self) -> Arrival {
        match self.content.take() {
            Some(content) => Arrival::Content(content),
            None => Arrival::Arrived(std::mem::take(&mut self.bytes)),
        }
    }

    /// Drains all bytes written so far (up to a turn's cap) because document pastes are megabytes
    /// while idle ticks run only a few times per second; nothing counts as arrived until pipe EOF.
    fn turn(&mut self, now: Instant) -> Arrival {
        if now.saturating_duration_since(self.started) >= DEADLINE {
            return Arrival::Failed(PasteFailure::Unreadable);
        }
        let mut chunk = ReadScratch([0_u8; 16 * 1024]);
        let mut read = 0;
        while read < PER_TURN {
            match self.pipe.read(&mut chunk[..]) {
                Ok(0) => return self.arrived(),
                Ok(n) => {
                    #[cfg(test)]
                    if self.refuse_allocation {
                        return Arrival::Failed(PasteFailure::TooLong);
                    }
                    if let Err(failure) = self.store(&chunk[..n]) {
                        return Arrival::Failed(failure);
                    }
                    self.started = now;
                    read += n;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Arrival::Waiting,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Arrival::Failed(PasteFailure::Unreadable),
            }
        }
        Arrival::Waiting
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        seeddesk_private_text::zero_bytes(&mut self.bytes);
    }
}

struct FieldPaste {
    reading: Reading,
    token: (u64, u64),
}

struct Incoming {
    reading: Reading,
    format: &'static str,
    selection: Option<Selection>,
}

impl Incoming {
    fn turn(&mut self, now: Instant) -> Option<Result<Received, PasteFailure>> {
        match self.reading.turn(now) {
            Arrival::Waiting => None,
            Arrival::Arrived(bytes) => Some(Ok(Received {
                format: self.format,
                bytes,
                selection: self.selection.take(),
                companions: Vec::new(),
                content: None,
            })),
            Arrival::Content(content) => Some(Ok(Received {
                format: self.format,
                bytes: Vec::new(),
                selection: self.selection.take(),
                companions: Vec::new(),
                content: Some(content),
            })),
            Arrival::Failed(failure) => Some(Err(failure)),
        }
    }
}

/// A primary form and optional companions, all bound to one source receipt.
struct Multipart {
    selection: Selection,
    parts: Vec<MultipartPart>,
    x11: Option<crate::x11::Selections>,
    x11_companions: Option<(u32, Vec<Want>)>,
}
struct MultipartPart {
    reading: Option<Incoming>,
    x11: Option<u64>,
    received: Option<Received>,
}
impl Drop for MultipartPart {
    fn drop(&mut self) {
        if let Some(received) = &mut self.received {
            wipe_received(received);
        }
    }
}
impl Multipart {
    fn turn(&mut self, now: Instant) -> Option<Result<Received, PasteFailure>> {
        for (index, part) in self.parts.iter_mut().enumerate() {
            let result = if let Some(incoming) = &mut part.reading {
                incoming.turn(now).map(|result| result.map(Some))
            } else if let (Some(x11), Some(id)) = (&self.x11, part.x11) {
                if index == 0 {
                    x11.take(id).map(|result| result.map(Some))
                } else {
                    x11.take_optional(id)
                }
            } else {
                None
            };
            if let Some(result) = result {
                part.reading = None;
                part.x11 = None;
                match result {
                    Ok(Some(received)) if received.selection.as_ref() == Some(&self.selection) => {
                        part.received = Some(received)
                    }
                    Ok(Some(mut received)) => {
                        wipe_received(&mut received);
                        return Some(Err(PasteFailure::Unreadable));
                    }
                    Ok(None) if index != 0 => {}
                    Ok(None) => return Some(Err(PasteFailure::Unreadable)),
                    Err(failure) => return Some(Err(failure)),
                }
            }
        }
        if let Some(primary_format) = self.parts[0]
            .received
            .as_ref()
            .map(|primary| primary.format)
        {
            if let Some((time, wants)) = self.x11_companions.take() {
                let x11 = self.x11.as_ref().expect("X11 companion source");
                for want in wants {
                    // The primary bytes already satisfy this companion; do
                    // not request a second copy of a large URI list.
                    if want.formats.contains(&primary_format) {
                        continue;
                    }
                    let id = match x11.request(want, time) {
                        Ok(Some(id)) => id,
                        Ok(None) => return Some(Err(PasteFailure::Unreadable)),
                        Err(failure) => return Some(Err(failure)),
                    };
                    self.parts.push(MultipartPart {
                        reading: None,
                        x11: Some(id),
                        received: None,
                    });
                    if x11.compound_identity(id).map(Selection::X11).as_ref()
                        != Some(&self.selection)
                    {
                        return Some(Err(PasteFailure::Unreadable));
                    }
                }
            }
        }
        if self
            .parts
            .iter()
            .any(|part| part.reading.is_some() || part.x11.is_some())
        {
            return None;
        }
        let Some(mut primary) = self.parts[0].received.take() else {
            return Some(Err(PasteFailure::Unreadable));
        };
        primary.companions = self
            .parts
            .iter_mut()
            .skip(1)
            .filter_map(|part| part.received.take())
            .collect();
        Some(Ok(primary))
    }
}
impl Drop for Multipart {
    fn drop(&mut self) {
        if let Some(x11) = &self.x11 {
            for part in &self.parts {
                if let Some(id) = part.x11 {
                    x11.cancel(id);
                }
            }
        }
    }
}

struct Writing {
    file: File,
    bytes: Payload,
    position: usize,
    started: Instant,
}

type DataSourceFactory = Box<
    dyn Fn(
        &wl_data_device_manager::WlDataDeviceManager,
        SourceData,
    ) -> wl_data_source::WlDataSource,
>;

#[derive(Default)]
pub struct Clipboard {
    x11: Option<crate::x11::Selections>,
    x11_field: Option<(u64, (u64, u64))>,
    x11_window: Option<u64>,
    x11_drop: Option<u64>,
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    device: Option<wl_data_device::WlDataDevice>,
    offer: Option<wl_data_offer::WlDataOffer>,
    pending_offer: Option<wl_data_offer::WlDataOffer>,
    source: Option<wl_data_source::WlDataSource>,
    reading: Option<FieldPaste>,
    failed: Option<((u64, u64), PasteFailure)>,
    window: Option<Incoming>,
    multipart: Option<Multipart>,
    #[cfg(test)]
    final_multipart_selection: Option<bool>,
    pasted: Option<Result<Received, PasteFailure>>,
    dropping: Option<Incoming>,
    dropped: Option<Result<Received, PasteFailure>>,
    writing: Vec<Writing>,
    serial: u32,
    /// How many copies this clipboard has begun, so a copy whose payloads are
    /// still being prepared knows when a later one took its place.
    copies: u64,
    /// The instance whose input authorized a prepared copy.
    copy_identity: Arc<()>,
    content_admission: ContentAdmission,
    in_process: Option<InProcess>,
    make_source: Option<DataSourceFactory>,
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        discard_received(&mut self.pasted);
        discard_received(&mut self.dropped);
        if let Some(x11) = &self.x11 {
            for id in [
                self.x11_window.take(),
                self.x11_drop.take(),
                self.x11_field.take().map(|(id, _)| id),
            ]
            .into_iter()
            .flatten()
            {
                x11.cancel(id);
            }
        }
    }
}

pub trait Handler {
    fn clipboard(&mut self) -> &mut Clipboard;
}

impl Clipboard {
    /// A clipboard served by the shell's X11 event source.
    #[allow(clippy::field_reassign_with_default)] // Drop keeps all remaining fields owned here.
    pub fn for_x11(selections: crate::x11::Selections) -> Self {
        let mut clipboard = Self::default();
        clipboard.x11 = Some(selections);
        clipboard
    }
    /// A clipboard that keeps its selection in this process: what a window
    /// without a compositor — a test window — copies to and pastes from.
    /// Every transfer still crosses a pipe, a turn's worth at a time, as one
    /// with a compositor does.
    #[allow(clippy::field_reassign_with_default)] // Drop keeps all remaining fields owned here.
    pub fn in_process() -> Self {
        let mut clipboard = Self::default();
        clipboard.in_process = Some(InProcess::default());
        clipboard.content_admission = ContentAdmission::isolated();
        clipboard
    }

    /// Put `payloads` on a clipboard kept in this process, one for each form
    /// they are offered in, as another program's copy would.
    pub fn hold(&mut self, payloads: Vec<(String, Vec<u8>)>) {
        if let Some(local) = self.in_process.as_mut() {
            local.hold(
                payloads
                    .into_iter()
                    .map(|(format, bytes)| (format, bytes.into()))
                    .collect(),
            );
        }
    }

    pub fn held(&self, format: &str) -> Option<Arc<[u8]>> {
        self.in_process
            .as_ref()?
            .payload(format)
            .map(|(_, bytes)| bytes.legacy_snapshot())
    }

    pub fn held_formats(&self) -> Vec<String> {
        self.in_process
            .as_ref()
            .map_or_else(Vec::new, InProcess::offered)
    }

    #[allow(clippy::field_reassign_with_default)] // Drop keeps all remaining fields owned here.
    pub fn bind<S>(globals: &GlobalList, queue: &QueueHandle<S>) -> Self
    where
        S: Dispatch<wl_data_device_manager::WlDataDeviceManager, ManagerData>
            + Dispatch<wl_data_source::WlDataSource, SourceData>
            + 'static,
    {
        let queue = queue.clone();
        let mut clipboard = Self::default();
        clipboard.manager = globals.bind(&queue, 1..=3, ManagerData).ok();
        clipboard.make_source = Some(Box::new(move |manager, payloads| {
            manager.create_data_source(&queue, payloads)
        }));
        clipboard
    }

    pub fn acquire<S>(&mut self, seat: &wl_seat::WlSeat, queue: &QueueHandle<S>)
    where
        S: Dispatch<wl_data_device::WlDataDevice, DeviceData> + 'static,
    {
        if self.device.is_none() {
            self.device = self
                .manager
                .as_ref()
                .map(|m| m.get_data_device(seat, queue, DeviceData));
        }
    }

    pub fn release(&mut self) {
        self.cancel_paste();
        if let Some(offer) = self.pending_offer.take() {
            offer.destroy();
        }
        if let Some(offer) = self.offer.take() {
            offer.destroy();
        }
        if let Some(device) = self.device.take() {
            if device.version() >= 2 {
                device.release();
            }
        }
    }

    pub fn serial(&mut self, serial: u32) {
        self.serial = serial;
    }
    /// Give up the paste a field asked for. A paste for the window itself, and
    /// a drop, are not a field's, and carry on.
    pub fn cancel_paste(&mut self) {
        self.reading = None;
        if let (Some(x11), Some((id, _))) = (&self.x11, self.x11_field.take()) {
            x11.cancel(id);
        }
    }
    /// Near ends of active incoming pipes for test windows to poll. Transfers finish only on EOF
    /// after every write-end copy closes, including copies briefly held by child processes spawned
    /// on other threads until exec.
    #[cfg(any(test, feature = "test-support"))]
    pub fn incoming_pipes(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        let mut pipes = Vec::new();
        if let Some(paste) = &self.reading {
            pipes.push(paste.reading.pipe.as_fd());
        }
        for incoming in [&self.window, &self.dropping].into_iter().flatten() {
            pipes.push(incoming.reading.pipe.as_fd());
        }
        if let Some(batch) = &self.multipart {
            pipes.extend(
                batch
                    .parts
                    .iter()
                    .filter_map(|part| part.reading.as_ref())
                    .map(|incoming| incoming.reading.pipe.as_fd()),
            );
        }
        pipes
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn outgoing_pipes(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        self.writing
            .iter()
            .map(|writing| writing.file.as_fd())
            .collect()
    }

    pub fn busy(&self) -> bool {
        self.reading.is_some()
            || self.window.is_some()
            || self.multipart.is_some()
            || self.dropping.is_some()
            || !self.writing.is_empty()
            || self.x11_field.is_some()
            || self.x11_window.is_some()
            || self.x11_drop.is_some()
    }

    /// Put a nonempty text selection on the clipboard, in each of the
    /// ordinary text formats. Empty text leaves the previous copy untouched;
    /// use [`Self::copy_text`] for an intentional empty text payload.
    pub fn copy(&mut self, text: String) -> bool {
        if !copyable(&text) {
            return false;
        }
        self.copy_text(text)
    }

    /// Put a text payload on the clipboard, including an empty one, in each
    /// of the ordinary text formats. Like [`Self::copy`], this requires the
    /// serial of the input that asked for the copy.
    pub fn copy_text(&mut self, text: String) -> bool {
        let bytes: Arc<[u8]> = text.into_bytes().into();
        self.offer_payloads(
            TYPES
                .iter()
                .map(|format| (*format, Arc::clone(&bytes)))
                .collect(),
        )
    }

    /// Publishes non-text payloads ordered best-first (e.g. [`PICTURE`] or file-list forms).
    /// Validates format names with no size quota since the bytes already exist in memory.
    pub fn copy_as(&mut self, payloads: Vec<(&'static str, Vec<u8>)>) -> bool {
        if !offerable(&payloads) {
            return false;
        }
        self.offer_payloads(
            payloads
                .into_iter()
                .map(|(format, bytes)| (format, bytes.into()))
                .collect(),
        )
    }

    /// Starts a copy whose payloads are prepared asynchronously (returns None if no input serial),
    /// completed via [`Clipboard::offer_prepared`]. Superseded by any newer local copy or external
    /// selection so late preparation cannot overwrite newer content.
    pub fn intend_copy(&mut self) -> Option<CopyIntent> {
        if self.serial == 0 {
            return None;
        }
        self.copies = self.copies.checked_add(1)?;
        Some(CopyIntent {
            serial: self.serial,
            copy: self.copies,
            selection: self.current_selection(),
            clipboard: Arc::clone(&self.copy_identity),
        })
    }

    /// Offers `prepared` under `intent`'s captured input serial rather than the latest input,
    /// moving only prepared handles. Returns false without publishing if superseded or no clipboard
    /// takes it.
    pub fn offer_prepared(&mut self, intent: CopyIntent, prepared: PreparedContent) -> bool {
        if !Arc::ptr_eq(&intent.clipboard, &self.copy_identity)
            || intent.copy != self.copies
            || intent.selection != self.current_selection()
        {
            return false;
        }
        self.offer_payloads_as(prepared.payloads, intent.serial)
    }

    /// X11 server rejects stale selection timestamps itself, so no client-side tracking is needed.
    fn current_selection(&self) -> Option<Selection> {
        if self.x11.is_some() {
            return None;
        }
        if let Some(local) = &self.in_process {
            return local.held.as_ref().map(|(copy, _)| Selection::Held(*copy));
        }
        self.offer
            .as_ref()
            .map(|offer| Selection::Offer(offer.id()))
    }

    fn offer_payloads(&mut self, payloads: Vec<(&'static str, Arc<[u8]>)>) -> bool {
        let serial = self.serial;
        self.offer_payloads_as(
            payloads
                .into_iter()
                .map(|(format, bytes)| (format, bytes.into()))
                .collect(),
            serial,
        )
    }

    /// Offer `payloads` for the input `serial` names: any copy waiting to be
    /// offered ([`Clipboard::intend_copy`]) is superseded.
    fn offer_payloads_as(&mut self, payloads: Vec<(&'static str, Payload)>, serial: u32) -> bool {
        let Some(next_copy) = self.copies.checked_add(1) else {
            return false;
        };
        self.copies = next_copy;
        if let Some(x11) = &self.x11 {
            return serial != 0 && x11.offer(payloads, serial);
        }
        if let Some(local) = self.in_process.as_mut() {
            // A copy names the input that asked for it, here as anywhere.
            if serial == 0 {
                return false;
            }
            local.hold(
                payloads
                    .into_iter()
                    .map(|(format, bytes)| (format.to_owned(), bytes))
                    .collect(),
            );
            return true;
        }
        let (Some(manager), Some(device)) = (&self.manager, &self.device) else {
            return false;
        };
        if serial == 0 {
            return false;
        }
        let Some(make_source) = &self.make_source else {
            return false;
        };
        let formats: Vec<&'static str> = payloads.iter().map(|(format, _)| *format).collect();
        let source = make_source(manager, SourceData(payloads));
        for mime in formats {
            source.offer(mime.into());
        }
        device.set_selection(Some(&source), serial);
        if let Some(previous) = self.source.replace(source) {
            previous.destroy();
        }
        true
    }

    /// Clears the clipboard after using a paste (e.g. moving cut files) only if it still holds the
    /// exact selection `pasted` read from, leaving any newer copy untouched.
    pub fn clear(&mut self, pasted: &Received) {
        self.clear_selection(pasted.selection.as_ref());
    }

    /// As [`Clipboard::clear`], from the receipt of what a paste read, which
    /// outlives the bytes it brought ([`Received::receipt`],
    /// [`ContentReceived::receipt`]).
    pub fn clear_receipt(&mut self, receipt: &SelectionReceipt) {
        self.clear_selection(receipt.0.as_ref());
    }

    fn clear_selection(&mut self, selection: Option<&Selection>) {
        if let (Some(x11), Some(Selection::X11(identity))) = (&self.x11, selection) {
            x11.clear(identity, self.serial);
            return;
        }
        if let Some(local) = self.in_process.as_mut() {
            let current = local.held.as_ref().map(|(copy, _)| Selection::Held(*copy));
            if self.serial != 0 && current.is_some() && selection == current.as_ref() {
                local.held = None;
            }
            return;
        }
        let (Some(device), Some(offer)) = (&self.device, &self.offer) else {
            return;
        };
        if self.serial == 0 || selection != Some(&Selection::Offer(offer.id())) {
            return;
        }
        device.set_selection(None, self.serial);
    }

    /// Ask for the clipboard's text for the field `token` names. An empty
    /// clipboard answers nothing at all; one that holds something other than
    /// text, or cannot be read, is a [`PasteFailure`] for that field.
    pub fn paste(&mut self, token: (u64, u64)) {
        self.cancel_paste();
        self.failed = None;
        if let Some(x11) = &self.x11 {
            match x11.request(Want::TEXT, self.serial) {
                Ok(Some(id)) => self.x11_field = Some((id, token)),
                Ok(None) => {}
                Err(failure) => self.failed = Some((token, failure)),
            }
            return;
        }
        if let Some(offered) = self.in_process.as_ref().map(InProcess::offered) {
            if offered.is_empty() {
                return;
            }
            let read = Want::TEXT
                .choose(&offered)
                .ok_or(PasteFailure::Unsuitable)
                .and_then(|format| self.receive_held(format, Want::TEXT.limit));
            match read {
                Ok((reading, _)) => self.reading = Some(FieldPaste { reading, token }),
                Err(failure) => self.failed = Some((token, failure)),
            }
            return;
        }
        let Some(offer) = &self.offer else {
            return;
        };
        let Some(format) = Want::TEXT.choose(&offered(offer)) else {
            self.failed = Some((token, PasteFailure::Unsuitable));
            return;
        };
        match receive(offer, format, Want::TEXT.limit) {
            Ok(reading) => self.reading = Some(FieldPaste { reading, token }),
            Err(failure) => self.failed = Some((token, failure)),
        }
    }

    /// Starts a window-level paste for `want`; returns false synchronously only if the clipboard is
    /// empty (other errors and data arrive via [`Clipboard::take_pasted`]). A later window paste
    /// replaces it; field operations never cancel it.
    pub fn paste_for_window(&mut self, want: Want) -> bool {
        self.multipart = None;
        self.window = None;
        discard_received(&mut self.pasted);
        if let Some(x11) = &self.x11 {
            if let Some(id) = self.x11_window.take() {
                x11.cancel(id);
            }
            return match x11.request(want, self.serial) {
                Ok(Some(id)) => {
                    self.x11_window = Some(id);
                    true
                }
                Ok(None) => false,
                Err(failure) => {
                    self.pasted = Some(Err(failure));
                    true
                }
            };
        }
        if let Some(offered) = self.in_process.as_ref().map(InProcess::offered) {
            if offered.is_empty() {
                return false;
            }
            let Some(format) = want.choose(&offered) else {
                self.pasted = Some(Err(PasteFailure::Unsuitable));
                return true;
            };
            match self
                .receive_held(format, want.limit)
                .and_then(|(reading, copy)| {
                    Ok((reading.content_mode(want, &self.content_admission)?, copy))
                }) {
                Ok((reading, copy)) => {
                    self.window = Some(Incoming {
                        reading,
                        format,
                        selection: Some(Selection::Held(copy)),
                    });
                }
                Err(failure) => self.pasted = Some(Err(failure)),
            }
            return true;
        }
        let Some(offer) = &self.offer else {
            return false;
        };
        let Some(format) = want.choose(&offered(offer)) else {
            self.pasted = Some(Err(PasteFailure::Unsuitable));
            return true;
        };
        match receive(offer, format, want.limit)
            .and_then(|reading| reading.content_mode(want, &self.content_admission))
        {
            Ok(reading) => {
                self.window = Some(Incoming {
                    reading,
                    format,
                    selection: Some(Selection::Offer(offer.id())),
                });
            }
            Err(failure) => self.pasted = Some(Err(failure)),
        }
        true
    }

    /// Read one preferred primary form and optional metadata from one offer.
    /// All requested parts must finish before delivery. A newer selection or
    /// paste discards the batch; missing optional forms are simply absent.
    pub fn paste_for_window_with_companions(
        &mut self,
        want: Want,
        companions: &'static [Want],
    ) -> bool {
        self.multipart = None;
        self.window = None;
        discard_received(&mut self.pasted);
        if let (Some(x11), Some(id)) = (&self.x11, self.x11_window.take()) {
            x11.cancel(id);
        }
        match self.start_multipart(want, companions) {
            Ok(Some(incoming)) => self.multipart = Some(incoming),
            Ok(None) => return false,
            Err(failure) => self.pasted = Some(Err(failure)),
        }
        true
    }

    fn start_multipart(
        &mut self,
        want: Want,
        companions: &[Want],
    ) -> Result<Option<Multipart>, PasteFailure> {
        if let Some(x11) = &self.x11 {
            let Some(id) = x11.request(want, self.serial)? else {
                return Ok(None);
            };
            let Some(identity) = x11.compound_identity(id) else {
                x11.cancel(id);
                return Err(PasteFailure::Unreadable);
            };
            let batch = Multipart {
                selection: Selection::X11(identity),
                parts: vec![MultipartPart {
                    reading: None,
                    x11: Some(id),
                    received: None,
                }],
                x11: Some(x11.clone()),
                x11_companions: Some((self.serial, companions.to_vec())),
            };
            return Ok(Some(batch));
        }
        let (selection, formats, offer) = if let Some(local) = &self.in_process {
            let Some((copy, _)) = &local.held else {
                return Ok(None);
            };
            (Selection::Held(*copy), local.offered(), None)
        } else {
            let Some(offer) = self.offer.clone() else {
                return Ok(None);
            };
            (Selection::Offer(offer.id()), offered(&offer), Some(offer))
        };
        let Some(primary) = want.choose(&formats) else {
            return Err(PasteFailure::Unsuitable);
        };
        let mut batch = Multipart {
            selection: selection.clone(),
            parts: Vec::new(),
            x11: None,
            x11_companions: None,
        };
        let chosen = std::iter::once((primary, want)).chain(
            companions
                .iter()
                .filter_map(|want| want.choose(&formats).map(|format| (format, *want))),
        );
        for (format, want) in chosen {
            if batch.parts.iter().any(|part| {
                part.reading
                    .as_ref()
                    .is_some_and(|reading| reading.format == format)
            }) {
                continue;
            }
            let reading = if let Some(offer) = &offer {
                receive(offer, format, want.limit)?
            } else {
                self.receive_held(format, want.limit)?.0
            };
            batch.parts.push(MultipartPart {
                reading: Some(Incoming {
                    reading: reading.content_mode(want, &self.content_admission)?,
                    format,
                    selection: Some(selection.clone()),
                }),
                x11: None,
                received: None,
            });
        }
        Ok(Some(batch))
    }

    fn multipart_selection_is_current(&self, selection: &Selection, final_check: bool) -> bool {
        #[cfg(test)]
        if final_check {
            if let Some(current) = self.final_multipart_selection {
                return current;
            }
        }
        match selection {
            Selection::Offer(id) => self.offer.as_ref().is_some_and(|offer| offer.id() == *id),
            Selection::Held(copy) => self
                .in_process
                .as_ref()
                .and_then(|local| local.held.as_ref())
                .is_some_and(|(current, _)| current == copy),
            Selection::X11(identity) => self
                .x11
                .as_ref()
                .is_some_and(|x11| x11.compound_identity_is_current(identity, final_check)),
        }
    }

    pub fn take_pasted(&mut self) -> Option<Result<Received, PasteFailure>> {
        self.pasted.take()
    }

    /// Reads a Wayland drop from `offer` matching `want` (returning false to refuse if nothing
    /// matches); results arrive via [`Clipboard::take_dropped`]. Keeps the offer alive until
    /// delivery and finishes with it afterwards; a later drop replaces this one.
    pub fn read_drop(
        &mut self,
        offer: &wl_data_offer::WlDataOffer,
        offered: &[String],
        want: Want,
    ) -> bool {
        self.dropping = None;
        discard_received(&mut self.dropped);
        let Some(format) = want.choose(offered) else {
            return false;
        };
        match receive(offer, format, want.limit)
            .and_then(|reading| reading.content_mode(want, &self.content_admission))
        {
            Ok(reading) => {
                self.dropping = Some(Incoming {
                    reading,
                    format,
                    selection: None,
                });
            }
            Err(failure) => self.dropped = Some(Err(failure)),
        }
        true
    }

    pub fn read_held_drop(&mut self, payloads: &[(String, Vec<u8>)], want: Want) -> bool {
        self.dropping = None;
        discard_received(&mut self.dropped);
        let offered = payloads
            .iter()
            .map(|(format, _)| format.clone())
            .collect::<Vec<_>>();
        let Some(format) = want.choose(&offered) else {
            return false;
        };
        let Some((_, bytes)) = payloads.iter().find(|(offered, _)| offered == format) else {
            return false;
        };
        match self
            .receive_bytes(&bytes.clone().into(), want.limit)
            .and_then(|reading| reading.content_mode(want, &self.content_admission))
        {
            Ok(reading) => {
                self.dropping = Some(Incoming {
                    reading,
                    format,
                    selection: None,
                });
            }
            Err(failure) => self.dropped = Some(Err(failure)),
        }
        true
    }

    pub fn cancel_x11_drop(&mut self) {
        if let Some(id) = self.x11_drop.take() {
            if let Some(x11) = &self.x11 {
                x11.cancel(id);
            }
        }
        discard_received(&mut self.dropped);
    }

    /// Read the XDND owner captured during negotiation, at the original drop
    /// timestamp, through the same bounded transport. Never adopt a new owner.
    pub fn read_x11_drop(&mut self, source: crate::x11::DragSource, want: Want, time: u32) -> bool {
        let Some(x11) = &self.x11 else {
            return false;
        };
        if let Some(id) = self.x11_drop.take() {
            x11.cancel(id);
        }
        discard_received(&mut self.dropped);
        match x11.request_drag(source, want, time) {
            Ok(Some(id)) => {
                self.x11_drop = Some(id);
                true
            }
            Ok(None) => false,
            Err(failure) => {
                self.dropped = Some(Err(failure));
                true
            }
        }
    }

    fn receive_held(
        &mut self,
        format: &str,
        limit: Option<usize>,
    ) -> Result<(Reading, u64), PasteFailure> {
        let (copy, bytes) = self
            .in_process
            .as_ref()
            .and_then(|local| local.payload(format))
            .ok_or(PasteFailure::Unsuitable)?;
        Ok((self.receive_bytes(&bytes, limit)?, copy))
    }

    fn receive_bytes(
        &mut self,
        bytes: &Payload,
        limit: Option<usize>,
    ) -> Result<Reading, PasteFailure> {
        if self.writing.len() >= MAX_WRITING {
            return Err(PasteFailure::Unreadable);
        }
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
            .map_err(|_| PasteFailure::Unreadable)?;
        nonblocking(&read).map_err(|_| PasteFailure::Unreadable)?;
        self.send(write, bytes);
        Ok(Reading::new(read, limit))
    }

    pub fn take_dropped(&mut self) -> Option<Result<Received, PasteFailure>> {
        self.dropped.take()
    }

    /// Write `bytes` into a pipe another program handed this window — the far
    /// end of a drag it carried out — a pipe's worth at a time, as a copy's
    /// are, and give up when the other end stops reading.
    pub fn hand_over(&mut self, fd: OwnedFd, bytes: Vec<u8>) {
        self.send(fd, &bytes.into());
    }

    /// Zero-copy variant of [`Self::hand_over`] for [`SharedPayload`]. Refused and completed
    /// writers release their handle; prepared storage keeps its admitted retirement until its last
    /// handle is released.
    pub fn hand_over_shared(&mut self, fd: OwnedFd, bytes: &SharedPayload) {
        self.send(fd, &bytes.0);
    }

    /// Runs bounded work per dispatch on active transfers. Returns completed field pastes directly
    /// on EOF; window pastes and drops arrive via [`Clipboard::take_pasted`] and
    /// [`Clipboard::take_dropped`].
    pub fn poll(&mut self, now: Instant) -> Option<((u64, u64), String)> {
        let mut field = None;
        if let Some(x11) = &self.x11 {
            x11.poll(now);
            if let Some((id, token)) = self.x11_field {
                if let Some(result) = x11.take(id) {
                    self.x11_field = None;
                    match result.and_then(|received| received.into_text()) {
                        Ok(text) => field = Some((token, text)),
                        Err(failure) => self.failed = Some((token, failure)),
                    }
                }
            }
            if let Some(id) = self.x11_window {
                if let Some(result) = x11.take(id) {
                    self.x11_window = None;
                    self.pasted = Some(result);
                }
            }
            if let Some(id) = self.x11_drop {
                if let Some(result) = x11.take(id) {
                    self.x11_drop = None;
                    self.dropped = Some(result);
                }
            }
        }
        self.writing.retain_mut(|writing| {
            if now.saturating_duration_since(writing.started) >= DEADLINE {
                return false;
            }
            let mut written = 0;
            while written < PER_TURN && writing.position < writing.bytes.len() {
                let end = (writing.position + 16 * 1024).min(writing.bytes.len());
                match writing.file.write(&writing.bytes[writing.position..end]) {
                    Ok(0) => return false,
                    Ok(n) => {
                        writing.started = now;
                        writing.position += n;
                        written += n;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return true,
                    Err(_) => return false,
                }
            }
            writing.position < writing.bytes.len()
        });
        if let Some(mut batch) = self.multipart.take() {
            if !self.multipart_selection_is_current(&batch.selection, false) {
                self.pasted = Some(Err(PasteFailure::Unreadable));
            } else if let Some(result) = batch.turn(now) {
                // Check again once all bytes have arrived; no metadata from a
                // replaced source may acquire the primary payload's authority.
                self.pasted = Some(
                    if self.multipart_selection_is_current(&batch.selection, true) {
                        result
                    } else {
                        if let Ok(mut received) = result {
                            wipe_received(&mut received);
                        }
                        Err(PasteFailure::Unreadable)
                    },
                );
            } else {
                self.multipart = Some(batch);
            }
        }
        if let Some(pasted) = self.window.as_mut().and_then(|window| window.turn(now)) {
            self.window = None;
            self.pasted = Some(pasted);
        }
        if let Some(dropped) = self.dropping.as_mut().and_then(|drop| drop.turn(now)) {
            self.dropping = None;
            self.dropped = Some(dropped);
        }
        let Some(paste) = self.reading.as_mut() else {
            return field;
        };
        let failure = match paste.reading.turn(now) {
            Arrival::Waiting => return None,
            // A field's paste is never kept in pieces ([`Want::content`]).
            Arrival::Content(_) => PasteFailure::Unsuitable,
            Arrival::Arrived(bytes) => match Received::new(MIME, bytes).into_text() {
                Ok(text) => {
                    let token = paste.token;
                    self.reading = None;
                    return Some((token, text));
                }
                Err(failure) => failure,
            },
            Arrival::Failed(failure) => failure,
        };
        self.failed = Some((paste.token, failure));
        self.reading = None;
        None
    }

    pub fn take_failure(&mut self) -> Option<((u64, u64), PasteFailure)> {
        self.failed.take()
    }

    fn send(&mut self, fd: OwnedFd, bytes: &Payload) {
        if self.writing.len() >= MAX_WRITING || nonblocking(&fd).is_err() {
            return;
        }
        self.writing.push(Writing {
            file: fd.into(),
            bytes: bytes.clone(),
            position: 0,
            started: Instant::now(),
        });
    }
}

fn offered(offer: &wl_data_offer::WlDataOffer) -> Vec<String> {
    offer
        .data::<OfferData>()
        .map(OfferData::types)
        .unwrap_or_default()
}

/// Ask `offer` for its bytes in `format`, over a pipe this window reads
/// without ever waiting on it. Only this end is made nonblocking: the other is
/// the writing program's, and how it writes is its own business.
fn receive(
    offer: &wl_data_offer::WlDataOffer,
    format: &'static str,
    limit: Option<usize>,
) -> Result<Reading, PasteFailure> {
    let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
        .map_err(|_| PasteFailure::Unreadable)?;
    // A larger pipe is a faster large paste, and nothing more: the ordinary
    // size still works, only slower.
    let _ = rustix::pipe::fcntl_setpipe_size(&read, PIPE_BYTES);
    nonblocking(&read).map_err(|_| PasteFailure::Unreadable)?;
    offer.receive(format.into(), write.as_fd());
    Ok(Reading::new(read, limit))
}

fn nonblocking(fd: &OwnedFd) -> rustix::io::Result<()> {
    rustix::fs::fcntl_getfl(fd)
        .and_then(|flags| rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK))
}

fn copyable(text: &str) -> bool {
    !text.is_empty()
}

/// Whether one copy has content and safely representable format names.
/// The payload bytes already exist; their size is not an admission quota.
fn offerable(payloads: &[(&'static str, Vec<u8>)]) -> bool {
    payloads.iter().any(|(_, bytes)| !bytes.is_empty())
        && payloads.iter().all(|(format, _)| {
            !format.is_empty()
                && format.trim() == *format
                && format
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() || byte == b' ')
                // A Wayland offer has an 8-byte header, a 4-byte string length,
                // and a NUL-terminated string padded to four bytes. Its total
                // size must fit the protocol's 16-bit message-size field.
                // This also fits X11's 16-bit atom-name length.
                && format
                    .len()
                    .checked_add(1)
                    .and_then(|length| length.checked_add(3))
                    .map(|length| length & !3)
                    .and_then(|length| length.checked_add(12))
                    .is_some_and(|length| u16::try_from(length).is_ok())
        })
}

impl<
        S: Handler
            + Dispatch<wl_data_device::WlDataDevice, DeviceData>
            + Dispatch<wl_data_offer::WlDataOffer, OfferData>
            + 'static,
    > Dispatch<wl_data_device::WlDataDevice, DeviceData, S> for Clipboard
{
    fn event(
        state: &mut S,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &DeviceData,
        _: &wayland::Connection,
        _: &QueueHandle<S>,
    ) {
        let clipboard = state.clipboard();
        match event {
            wl_data_device::Event::DataOffer { id } => {
                if let Some(previous) = clipboard.pending_offer.replace(id) {
                    previous.destroy();
                }
            }
            wl_data_device::Event::Selection { id } => {
                if clipboard.pending_offer.as_ref() == id.as_ref() {
                    clipboard.pending_offer.take();
                }
                if clipboard.offer != id {
                    if let Some(previous) = clipboard.offer.take() {
                        previous.destroy();
                    }
                    clipboard.offer = id;
                }
            }
            wl_data_device::Event::Enter {
                id: Some(offer), ..
            } => {
                // Drag tracking belongs to the app's own data device, so this handler clears
                // `pending_offer` and destroys the offer; drop data is read later only via
                // `read_drop`.
                if clipboard.pending_offer.as_ref() == Some(&offer) {
                    clipboard.pending_offer.take();
                }
                offer.destroy();
            }
            _ => {}
        }
    }
    wayland::event_created_child!(S, wl_data_device::WlDataDevice, [0 => (wl_data_offer::WlDataOffer, OfferData::default())]);
}

impl<S: Handler + Dispatch<wl_data_offer::WlDataOffer, OfferData>>
    Dispatch<wl_data_offer::WlDataOffer, OfferData, S> for Clipboard
{
    fn event(
        _: &mut S,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        data: &OfferData,
        _: &wayland::Connection,
        _: &QueueHandle<S>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            data.offered(mime_type);
        }
    }
}

impl<S: Handler + Dispatch<wl_data_source::WlDataSource, SourceData>>
    Dispatch<wl_data_source::WlDataSource, SourceData, S> for Clipboard
{
    fn event(
        state: &mut S,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        data: &SourceData,
        _: &wayland::Connection,
        _: &QueueHandle<S>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                if let Some(bytes) = data.payload(&mime_type) {
                    state.clipboard().send(fd, bytes);
                }
            }
            wl_data_source::Event::Cancelled => {
                let clipboard = state.clipboard();
                if clipboard.source.as_ref() == Some(source) {
                    clipboard.source.take();
                    source.destroy();
                }
            }
            _ => {}
        }
    }
}

impl<S: Dispatch<wl_data_device_manager::WlDataDeviceManager, ManagerData>>
    Dispatch<wl_data_device_manager::WlDataDeviceManager, ManagerData, S> for Clipboard
{
    fn event(
        _: &mut S,
        _: &wl_data_device_manager::WlDataDeviceManager,
        _: wl_data_device_manager::Event,
        _: &ManagerData,
        _: &wayland::Connection,
        _: &QueueHandle<S>,
    ) {
    }
}

#[macro_export]
macro_rules! delegate_clipboard {
    ($state:ty) => {
        $crate::clipboard::wayland::delegate_dispatch!($state: [$crate::clipboard::wayland::protocol::wl_data_device_manager::WlDataDeviceManager: $crate::clipboard::ManagerData] => $crate::clipboard::Clipboard);
        $crate::clipboard::wayland::delegate_dispatch!($state: [$crate::clipboard::wayland::protocol::wl_data_device::WlDataDevice: $crate::clipboard::DeviceData] => $crate::clipboard::Clipboard);
        $crate::clipboard::wayland::delegate_dispatch!($state: [$crate::clipboard::wayland::protocol::wl_data_offer::WlDataOffer: $crate::clipboard::OfferData] => $crate::clipboard::Clipboard);
        $crate::clipboard::wayland::delegate_dispatch!($state: [$crate::clipboard::wayland::protocol::wl_data_source::WlDataSource: $crate::clipboard::SourceData] => $crate::clipboard::Clipboard);
    };
}

#[cfg(test)]
#[path = "clipboard_drag_tests.rs"]
mod drag_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::net::UnixStream;

    struct ObservedWipe {
        allocation: usize,
        bytes: Vec<u8>,
    }
    thread_local! {
        static OBSERVED_WIPES: RefCell<Option<Vec<ObservedWipe>>> = const { RefCell::new(None) };
    }
    pub(super) fn observe_wiped(received: &Received) {
        OBSERVED_WIPES.with(|observed| {
            if let Some(observed) = observed.borrow_mut().as_mut() {
                // Inspect the actual owned allocation after wiping, while it
                // is still live. No observer ever reads released memory.
                observed.push(ObservedWipe {
                    allocation: received.bytes.as_ptr() as usize,
                    bytes: received.bytes.clone(),
                });
            }
        });
    }
    fn capture_wipes<T>(run: impl FnOnce() -> T) -> (T, Vec<ObservedWipe>) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                OBSERVED_WIPES.with(|observed| *observed.borrow_mut() = None);
            }
        }
        OBSERVED_WIPES.with(|observed| {
            assert!(observed.borrow_mut().replace(Vec::new()).is_none());
        });
        let _reset = Reset;
        let result = run();
        let observed = OBSERVED_WIPES.with(|observed| observed.borrow_mut().take().unwrap());
        (result, observed)
    }
    fn owned_regions(received: &Received) -> Vec<(usize, usize)> {
        std::iter::once((received.bytes.as_ptr() as usize, received.bytes.len()))
            .chain(received.companions.iter().flat_map(owned_regions))
            .collect()
    }
    fn assert_wiped(regions: &[(usize, usize)], observed: &[ObservedWipe]) {
        assert_eq!(observed.len(), regions.len());
        for (allocation, length) in regions {
            let matching: Vec<_> = observed
                .iter()
                .filter(|wipe| wipe.allocation == *allocation)
                .collect();
            assert_eq!(matching.len(), 1, "each owned allocation was wiped once");
            assert_eq!(matching[0].bytes.len(), *length);
            assert!(matching[0].bytes.iter().all(|byte| *byte == 0));
        }
    }

    fn incoming(limit: Option<usize>) -> (Reading, UnixStream) {
        let (read, write) = UnixStream::pair().unwrap();
        read.set_nonblocking(true).unwrap();
        (Reading::new(OwnedFd::from(read), limit), write)
    }
    fn read_into(clipboard: &mut Clipboard) -> UnixStream {
        let (reading, write) = incoming(Some(MAX_BYTES));
        clipboard.reading = Some(FieldPaste {
            reading,
            token: (17, 23),
        });
        write
    }
    fn paste_for_window_into(clipboard: &mut Clipboard, want: Want) -> UnixStream {
        let (reading, write) = incoming(want.limit);
        clipboard.window = Some(Incoming {
            reading: reading
                .content_mode(want, &clipboard.content_admission)
                .expect("content cleanup is available"),
            format: want.formats[0],
            selection: None,
        });
        write
    }
    fn drop_into(clipboard: &mut Clipboard, want: Want) -> UnixStream {
        let (reading, write) = incoming(want.limit);
        clipboard.dropping = Some(Incoming {
            reading: reading
                .content_mode(want, &clipboard.content_admission)
                .expect("content cleanup is available"),
            format: want.formats[0],
            selection: None,
        });
        write
    }
    fn drain(clipboard: &mut Clipboard, reader: &mut UnixStream) -> Vec<u8> {
        reader.set_nonblocking(true).unwrap();
        let mut received = Vec::new();
        let mut chunk = [0; 64 * 1024];
        while clipboard.busy() {
            clipboard.poll(Instant::now());
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => received.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("{e}"),
                }
            }
        }
        received
    }

    #[test]
    fn paste_is_atomic_until_eof_and_carries_its_destination() {
        let mut clipboard = Clipboard::default();
        let mut writer = read_into(&mut clipboard);
        writer.write_all("hé".as_bytes()).unwrap();
        assert!(clipboard.poll(Instant::now()).is_none());
        assert!(clipboard.busy());
        writer.write_all("界".as_bytes()).unwrap();
        assert!(clipboard.poll(Instant::now()).is_none());
        drop(writer);
        assert_eq!(
            clipboard.poll(Instant::now()),
            Some(((17, 23), "hé界".into()))
        );
        assert!(!clipboard.busy());
    }
    #[test]
    fn incomplete_invalid_cancelled_and_expired_pastes_are_never_inserted() {
        let mut clipboard = Clipboard::default();
        let mut writer = read_into(&mut clipboard);
        writer.write_all(&[0xff]).unwrap();
        drop(writer);
        assert!(clipboard.poll(Instant::now()).is_none());
        assert!(clipboard.poll(Instant::now()).is_none());
        assert!(!clipboard.busy());
        assert_eq!(
            clipboard.take_failure(),
            Some(((17, 23), PasteFailure::Unsuitable)),
            "bytes that are not text are said to be so, for their field"
        );
        assert_eq!(clipboard.take_failure(), None, "and only once");
        let writer = read_into(&mut clipboard);
        clipboard.cancel_paste();
        assert!(clipboard.poll(Instant::now()).is_none());
        assert_eq!(
            clipboard.take_failure(),
            None,
            "a cancelled paste is no failure"
        );
        drop(writer);
        let _writer = read_into(&mut clipboard);
        let deadline = clipboard.reading.as_ref().unwrap().reading.started + DEADLINE;
        assert!(clipboard.poll(deadline).is_none());
        assert!(!clipboard.busy());
        assert_eq!(
            clipboard.take_failure(),
            Some(((17, 23), PasteFailure::Unreadable))
        );
    }
    #[test]
    fn transfers_are_nonblocking_bounded_and_keep_the_copied_bytes() {
        let mut clipboard = Clipboard::default();
        let (mut reader, writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let copied = "é".repeat(MAX_BYTES / 2);
        clipboard.send(writer.into(), &copied.as_bytes().into());
        let mut received = Vec::new();
        for _ in 0..100 {
            clipboard.poll(Instant::now());
            let mut chunk = [0; 16 * 1024];
            match reader.read(&mut chunk) {
                Ok(n) => received.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(received, copied.as_bytes());
        assert!(!clipboard.busy());
        let writer = read_into(&mut clipboard);
        let too_large = "x".repeat(MAX_BYTES + 1);
        clipboard.send(writer.into(), &too_large.as_bytes().into());
        for _ in 0..100 {
            assert!(clipboard.poll(Instant::now()).is_none());
        }
        assert!(
            !clipboard.busy(),
            "oversized reads are discarded and their writers are reaped"
        );
        assert_eq!(
            clipboard.take_failure(),
            Some(((17, 23), PasteFailure::TooLong))
        );
    }
    /// A copy is already in the window's memory, so it may be a whole message
    /// rather than a field's line, and is handed over whole however small the
    /// pipe it goes down.
    #[test]
    fn a_whole_document_is_copied_whole_and_only_a_paste_is_kept_small() {
        let text = "x".repeat(MAX_BYTES + 1);
        let mut local = Clipboard::in_process();
        local.serial(1);
        assert!(local.copy(text.clone()));
        assert!(!local.copy(String::new()));
        assert_eq!(local.held(MIME).unwrap().as_ref(), text.as_bytes());
        let mut clipboard = Clipboard::default();
        let (mut reader, writer) = UnixStream::pair().unwrap();
        let copied = "a\u{e9}b".repeat(MAX_BYTES);
        clipboard.send(writer.into(), &copied.as_bytes().into());
        let received = drain(&mut clipboard, &mut reader);
        assert_eq!(received.len(), copied.len());
        assert_eq!(received, copied.as_bytes());
    }

    #[test]
    fn large_text_copy_pastes_whole_beyond_former_quotas() {
        for size in [5 * 1024 * 1024, 16 * 1024 * 1024 + 1] {
            let text = format!("{}é", "x".repeat(size));
            let mut clipboard = Clipboard::in_process();
            clipboard.serial(1);
            assert!(clipboard.copy(text.clone()));
            assert!(clipboard.paste_for_window(Want::LARGE_TEXT));
            let now = clipboard.window.as_ref().unwrap().reading.started;
            while clipboard.busy() {
                clipboard.poll(now);
            }
            assert_eq!(
                clipboard.take_pasted().unwrap().unwrap().bytes,
                text.as_bytes()
            );
        }
    }

    #[test]
    fn incoming_deadline_tracks_progress_and_memory_refusal_keeps_no_prefix() {
        let (mut reading, mut writer) = incoming(None);
        let start = reading.started;
        writer.write_all(b"a").unwrap();
        assert!(matches!(
            reading.turn(start + Duration::from_secs(9)),
            Arrival::Waiting
        ));
        assert!(matches!(
            reading.turn(start + Duration::from_secs(18)),
            Arrival::Waiting
        ));
        writer.write_all(b"b").unwrap();
        assert!(matches!(
            reading.turn(start + Duration::from_secs(18)),
            Arrival::Waiting
        ));
        assert_eq!(reading.bytes, b"ab");
        assert!(matches!(
            reading.turn(start + Duration::from_secs(28)),
            Arrival::Failed(PasteFailure::Unreadable)
        ));
        let mut clipboard = Clipboard::default();
        let mut writer = paste_for_window_into(&mut clipboard, Want::LARGE_TEXT);
        clipboard.window.as_mut().unwrap().reading.refuse_allocation = true;
        writer.write_all(b"never inserted").unwrap();
        clipboard.poll(start);
        assert_eq!(clipboard.take_pasted(), Some(Err(PasteFailure::TooLong)));
        assert!(!clipboard.busy());
    }

    #[test]
    fn a_copy_hands_over_each_form_it_offered_and_nothing_else() {
        let text: Arc<[u8]> = b"words".as_slice().into();
        let copied = SourceData(
            TYPES
                .iter()
                .map(|format| (*format, Arc::clone(&text).into()))
                .collect(),
        );
        for format in TYPES {
            assert_eq!(
                copied.payload(format).map(|bytes| &bytes[..]),
                Some(&b"words"[..])
            );
        }
        assert_eq!(Arc::strong_count(&text), 1 + TYPES.len());
        let files = SourceData(vec![
            (
                "x-special/gnome-copied-files",
                b"cut\nfile:///a".as_slice().into(),
            ),
            ("text/uri-list", b"file:///a\r\n".as_slice().into()),
        ]);
        assert_eq!(
            files.payload("text/uri-list").map(|bytes| &bytes[..]),
            Some(&b"file:///a\r\n"[..])
        );
        assert!(files.payload(PICTURE).is_none());
        assert!(files.payload("text/uri-list ").is_none());
    }

    #[test]
    fn a_picture_copy_has_no_publication_quota_and_validates_its_format_names() {
        for size in [
            16 * 1024 * 1024 + 1,
            MAX_PICTURE_BYTES,
            MAX_PICTURE_BYTES + 1,
        ] {
            let payloads = vec![(PICTURE, vec![0x5a; size])];
            assert!(offerable(&payloads));
            let mut clipboard = Clipboard::in_process();
            clipboard.serial(1);
            assert!(clipboard.copy_as(payloads));
            let held = clipboard.held(PICTURE).unwrap();
            assert_eq!(held.len(), size);
            assert!(held.iter().all(|byte| *byte == 0x5a));
        }
        assert!(!offerable(&[]));
        assert!(!offerable(&[(PICTURE, Vec::new())]));
        assert!(offerable(&[
            ("text/uri-list", Vec::new()),
            (PICTURE, vec![1])
        ]));
        assert!(offerable(&[("UTF8_STRING", vec![1])]));
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        assert!(clipboard.copy_as(vec![(PICTURE, vec![7])]));
        for format in [
            "",
            "image/p\0ng",
            "image/p\nng",
            "image/pnö",
            "image/png ",
            " ",
        ] {
            assert!(!offerable(&[(format, vec![1])]));
            assert!(!clipboard.copy_as(vec![(format, vec![1])]));
            assert_eq!(clipboard.held(PICTURE).unwrap().as_ref(), &[7]);
        }
        // The longest one-string offer fitting a Wayland message is accepted;
        // the next byte needs a larger padded message than its header can name.
        static LONGEST_FORMAT: [u8; u16::MAX as usize - 16] = [b'x'; u16::MAX as usize - 16];
        static TOO_LONG_FORMAT: [u8; u16::MAX as usize - 15] = [b'x'; u16::MAX as usize - 15];
        assert!(offerable(&[(
            std::str::from_utf8(&LONGEST_FORMAT).unwrap(),
            vec![1]
        )]));
        assert!(!offerable(&[(
            std::str::from_utf8(&TOO_LONG_FORMAT).unwrap(),
            vec![1]
        )]));
    }

    #[test]
    fn a_paste_past_its_limit_is_given_up_and_says_so() {
        let mut clipboard = Clipboard::default();
        let mut writer = paste_for_window_into(&mut clipboard, Want::new(&TYPES, 8));
        writer.write_all(b"123456789").unwrap();
        assert!(clipboard.poll(Instant::now()).is_none());
        assert!(!clipboard.busy(), "a paste past its limit is given up");
        assert_eq!(clipboard.take_pasted(), Some(Err(PasteFailure::TooLong)));
        assert_eq!(clipboard.take_pasted(), None, "and says it once");
    }

    #[test]
    fn a_document_sized_paste_is_read_as_fast_as_it_is_written() {
        let size = 3 * 1024 * 1024;
        let mut clipboard = Clipboard::default();
        let mut writer = paste_for_window_into(&mut clipboard, Want::LARGE_TEXT);
        writer.set_nonblocking(true).unwrap();
        let pasted = "x".repeat(size);
        let mut written = 0;
        while written < pasted.len() {
            match writer.write(&pasted.as_bytes()[written..]) {
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            assert!(clipboard.poll(Instant::now()).is_none());
            assert_eq!(
                clipboard
                    .window
                    .as_ref()
                    .map(|window| window.reading.bytes.len()),
                Some(written),
                "one turn read all that was waiting"
            );
        }
        drop(writer);
        assert!(clipboard.poll(Instant::now()).is_none());
        assert_eq!(
            clipboard
                .take_pasted()
                .map(|pasted| pasted.and_then(Received::into_text)),
            Some(Ok(pasted)),
            "and a paste the size of a document arrives whole"
        );
    }

    #[test]
    fn a_window_paste_and_a_drop_outlive_a_fields_paste() {
        let picture = Want::new(&PICTURE_TYPES, MAX_PICTURE_BYTES);
        let mut clipboard = Clipboard::default();
        let mut pasting = paste_for_window_into(&mut clipboard, picture);
        let mut dropping = drop_into(&mut clipboard, Want::new(&["text/uri-list"], 64));
        let field = read_into(&mut clipboard);
        pasting.write_all(b"\x89PNG").unwrap();
        dropping.write_all(b"file:///a\r\n").unwrap();
        assert!(clipboard.poll(Instant::now()).is_none());
        clipboard.cancel_paste();
        drop(field);
        assert!(clipboard.busy(), "only the field's paste was given up");
        drop(pasting);
        drop(dropping);
        assert!(clipboard.poll(Instant::now()).is_none());
        assert_eq!(clipboard.take_failure(), None);
        assert_eq!(
            clipboard.take_pasted(),
            Some(Ok(Received::new(PICTURE, b"\x89PNG".to_vec())))
        );
        assert_eq!(
            clipboard.take_dropped(),
            Some(Ok(Received::new(
                "text/uri-list",
                b"file:///a\r\n".to_vec()
            )))
        );
        assert!(!clipboard.busy());
    }

    #[test]
    fn a_later_window_paste_replaces_an_earlier_and_a_stalled_one_ends() {
        let mut clipboard = Clipboard::default();
        let mut earlier = paste_for_window_into(&mut clipboard, Want::TEXT);
        earlier.write_all(b"earlier").unwrap();
        assert!(clipboard.poll(Instant::now()).is_none());
        let mut later = paste_for_window_into(&mut clipboard, Want::TEXT);
        later.write_all(b"later").unwrap();
        drop(earlier);
        drop(later);
        assert!(clipboard.poll(Instant::now()).is_none());
        assert_eq!(
            clipboard
                .take_pasted()
                .map(|pasted| pasted.and_then(Received::into_text)),
            Some(Ok("later".to_owned()))
        );
        let _stalled = drop_into(&mut clipboard, Want::TEXT);
        let deadline = clipboard.dropping.as_ref().unwrap().reading.started + DEADLINE;
        assert!(clipboard.poll(deadline).is_none());
        assert_eq!(
            clipboard.take_dropped(),
            Some(Err(PasteFailure::Unreadable))
        );
        assert!(!clipboard.busy());
    }

    #[test]
    fn what_arrived_is_text_only_when_it_is_or_once_it_is_repaired() {
        let valid = Received::new(MIME, "hé".as_bytes().to_vec());
        assert_eq!(valid.into_text(), Ok("hé".to_owned()));
        let broken = || Received::new(MIME, b"a\xffb\xc3".to_vec());
        assert_eq!(broken().into_text(), Err(PasteFailure::Unsuitable));
        assert_eq!(broken().into_repaired_text(), "a\u{fffd}b\u{fffd}");
        assert_eq!(
            Received::new(MIME, "fine".as_bytes().to_vec()).into_repaired_text(),
            "fine"
        );
    }

    /// Text-only pastes take a reading of a copied picture when no natural
    /// text is offered. Publishing text still uses only the natural formats.
    #[test]
    fn a_paste_reads_the_best_form_it_takes() {
        let offered = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        let picture = offered(&[PICTURE, seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE]);
        assert_eq!(
            Want::LARGE_TEXT.choose(&picture),
            Some(seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE)
        );
        assert_eq!(
            Want::TEXT.choose(&picture),
            Some(seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE)
        );
        let both = offered(&[
            "text/plain",
            seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE,
            MIME,
        ]);
        assert_eq!(Want::LARGE_TEXT.choose(&both), Some(MIME));
        assert_eq!(Want::TEXT.choose(&both), Some(MIME));
        for (index, natural) in TYPES.iter().enumerate() {
            let mut forms = picture.clone();
            forms.extend(
                TYPES[index..]
                    .iter()
                    .rev()
                    .map(|format| (*format).to_owned()),
            );
            assert_eq!(Want::TEXT.choose(&forms), Some(*natural));
            assert_eq!(Want::LARGE_TEXT.choose(&forms), Some(*natural));
            let native_offer = OfferData::default();
            for form in forms {
                native_offer.offered(form);
            }
            assert_eq!(Want::TEXT.choose(&native_offer.types()), Some(*natural));
        }
        assert_eq!(Want::TEXT.choose(&offered(&[PICTURE])), None);
        assert_eq!(Want::TEXT.choose(&offered(&["text/html"])), None);
        assert_eq!(Want::TEXT.choose(&[]), None);
        assert_eq!(
            Want::TEXT.choose(&offered(&["text/plain", "UTF8_STRING"])),
            Some("text/plain")
        );
        let pictures = Want::new(&PICTURE_TYPES, MAX_PICTURE_BYTES);
        assert_eq!(
            pictures.choose(&offered(&["image/x-png", "text/uri-list"])),
            Some("image/x-png")
        );
        assert_eq!(pictures.choose(&offered(&["text/html"])), None);
        assert_eq!(pictures.choose(&[]), None);
    }

    /// An offer's list of forms is read up to a bound, so a program naming
    /// endless forms costs the window nothing, while every real one is kept.
    #[test]
    fn an_offers_list_of_forms_is_bounded() {
        let offer = OfferData::default();
        offer.offered(PICTURE.to_owned());
        offer.offered(PICTURE.to_owned());
        offer.offered("x".repeat(MAX_FORMAT_NAME + 1));
        for index in 0..2 * MAX_OFFERED {
            offer.offered(format!("application/x-{index}"));
        }
        let types = offer.types();
        assert_eq!(types.len(), MAX_OFFERED);
        assert_eq!(types[0], PICTURE, "named once, however often it is named");
        assert!(types.iter().all(|name| name.len() <= MAX_FORMAT_NAME));
    }

    #[test]
    fn a_drags_bytes_are_handed_over_without_waiting() {
        let mut clipboard = Clipboard::default();
        let (mut reader, writer) = UnixStream::pair().unwrap();
        let carried = b"file:///a\r\n".repeat(64 * 1024);
        clipboard.hand_over(writer.into(), carried.clone());
        assert_eq!(drain(&mut clipboard, &mut reader), carried);
    }

    fn settle(clipboard: &mut Clipboard) -> Option<((u64, u64), String)> {
        let mut arrived = None;
        for _ in 0..64 {
            if let Some(paste) = clipboard.poll(Instant::now()) {
                arrived = Some(paste);
            }
            if !clipboard.busy() {
                return arrived;
            }
        }
        panic!("a transfer within this process never finished");
    }

    #[test]
    fn a_clipboard_in_this_process_holds_a_copy_once_an_input_asked_for_it() {
        let mut clipboard = Clipboard::in_process();
        assert!(
            !clipboard.copy("early".to_owned()),
            "a copy names the input that asked for it"
        );
        clipboard.serial(7);
        assert!(clipboard.copy("words".to_owned()));
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"words"[..]));
        assert_eq!(clipboard.held_formats(), TYPES.map(str::to_owned).to_vec());
        assert!(clipboard.held(PICTURE).is_none());
    }

    #[test]
    fn explicit_empty_text_replaces_a_copy_only_when_an_input_asked_for_it() {
        let mut unavailable = Clipboard::default();
        unavailable.serial(1);
        assert!(!unavailable.copy_text(String::new()));

        let mut clipboard = Clipboard::in_process();
        assert!(!clipboard.copy_text(String::new()));
        assert!(clipboard.held_formats().is_empty());
        clipboard.serial(7);
        assert!(clipboard.copy("previous".to_owned()));
        assert!(!clipboard.copy(String::new()));
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"previous"[..]));

        clipboard.serial(0);
        assert!(!clipboard.copy_text(String::new()));
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"previous"[..]));

        clipboard.serial(8);
        assert!(clipboard.copy_text(String::new()));
        assert_eq!(clipboard.held_formats(), TYPES.map(str::to_owned).to_vec());
        for format in TYPES {
            assert_eq!(clipboard.held(format).as_deref(), Some(&b""[..]));
        }
    }

    #[test]
    fn explicit_empty_text_arrives_at_eof_for_window_and_field_pastes() {
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        assert!(clipboard.copy_text(String::new()));
        assert!(clipboard.paste_for_window(Want::TEXT));
        assert!(clipboard.busy());
        assert_eq!(clipboard.take_pasted(), None, "the pipe must finish first");
        let now = clipboard.window.as_ref().unwrap().reading.started;
        assert_eq!(clipboard.poll(now), None);
        let received = clipboard.take_pasted().unwrap().unwrap();
        assert_eq!(received.format, MIME);
        assert!(received.bytes.is_empty());
        assert_eq!(received.into_text(), Ok(String::new()));
        assert_eq!(clipboard.take_pasted(), None, "delivered only once");
        assert!(!clipboard.busy());

        clipboard.paste((11, 12));
        assert!(clipboard.busy());
        let now = clipboard.reading.as_ref().unwrap().reading.started;
        assert_eq!(clipboard.poll(now), Some(((11, 12), String::new())));
        assert_eq!(clipboard.take_failure(), None);
        assert!(!clipboard.busy());
    }

    #[test]
    fn a_field_paste_from_this_process_arrives_through_a_pipe() {
        let mut clipboard = Clipboard::in_process();
        clipboard.paste((1, 2));
        assert!(!clipboard.busy(), "an empty clipboard answers nothing");
        assert_eq!(clipboard.take_failure(), None);

        clipboard.hold(vec![("text/plain".to_owned(), b"pasted".to_vec())]);
        clipboard.paste((1, 2));
        assert!(clipboard.busy(), "it is read, not handed over at once");
        assert_eq!(settle(&mut clipboard), Some(((1, 2), "pasted".to_owned())));

        clipboard.hold(vec![(PICTURE.to_owned(), b"\x89PNG".to_vec())]);
        clipboard.paste((3, 4));
        assert_eq!(
            clipboard.take_failure(),
            Some(((3, 4), PasteFailure::Unsuitable)),
            "a picture is not a field's"
        );
    }

    /// Guards against multithreaded child spawning holding a duplicate pipe write fd until exec:
    /// the paste must stay pending and report the pipe in `incoming_pipes` until every far-end copy
    /// closes, then arrive immediately.
    #[test]
    fn a_paste_waits_for_every_copy_of_its_far_end_and_names_the_pipes_it_waits_on() {
        let mut clipboard = Clipboard::in_process();
        clipboard.hold(vec![("text/plain".to_owned(), b"pasted".to_vec())]);
        clipboard.paste((1, 2));
        assert_eq!(
            (
                clipboard.incoming_pipes().len(),
                clipboard.outgoing_pipes().len()
            ),
            (1, 1),
            "a paste under way names the pipe it reads and the one written into"
        );
        let inherited = clipboard.outgoing_pipes()[0]
            .try_clone_to_owned()
            .expect("a copy of the far end, as a starting child holds one");
        for _ in 0..1024 {
            assert_eq!(clipboard.poll(Instant::now()), None);
        }
        assert!(
            clipboard.busy() && clipboard.outgoing_pipes().is_empty(),
            "every byte was written, and the paste still waits for the end of its pipe"
        );
        assert_eq!(clipboard.incoming_pipes().len(), 1);
        drop(inherited);
        assert_eq!(settle(&mut clipboard), Some(((1, 2), "pasted".to_owned())));
        assert!(clipboard.incoming_pipes().is_empty() && clipboard.outgoing_pipes().is_empty());
    }

    #[test]
    fn copied_picture_text_reaches_fields_with_natural_priority_and_the_same_byte_bound() {
        let derived = seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE;
        let mut cases = vec![
            (
                vec![(derived.to_owned(), b"picture reading".to_vec())],
                Some("picture reading".to_owned()),
                None,
            ),
            (
                vec![(derived.to_owned(), vec![0xff])],
                None,
                Some(PasteFailure::Unsuitable),
            ),
            (
                vec![(derived.to_owned(), vec![b'x'; MAX_BYTES])],
                Some("x".repeat(MAX_BYTES)),
                None,
            ),
            (
                vec![(derived.to_owned(), vec![b'x'; MAX_BYTES + 1])],
                None,
                Some(PasteFailure::TooLong),
            ),
        ];
        for (index, natural) in TYPES.iter().enumerate() {
            let mut forms = vec![(derived.to_owned(), b"picture reading".to_vec())];
            forms.extend(
                TYPES[index..]
                    .iter()
                    .rev()
                    .map(|format| ((*format).to_owned(), format.as_bytes().to_vec())),
            );
            cases.push((forms, Some((*natural).to_owned()), None));
        }
        for (forms, text, failure) in cases {
            let mut clipboard = Clipboard::in_process();
            clipboard.hold(forms);
            let token = (31, 41);
            clipboard.paste(token);
            let now = clipboard
                .reading
                .as_ref()
                .map(|paste| paste.reading.started)
                .unwrap_or_else(seeddesk_ui::clock::behaviour);
            let mut arrived = None;
            for _ in 0..1024 {
                if let Some(value) = clipboard.poll(now) {
                    assert!(arrived.replace(value).is_none());
                }
                if !clipboard.busy() {
                    break;
                }
            }
            assert!(
                !clipboard.busy(),
                "the fixed input must finish within bounded turns"
            );
            assert_eq!(arrived, text.map(|text| (token, text)));
            assert_eq!(
                clipboard.take_failure(),
                failure.map(|failure| (token, failure))
            );
        }
    }

    #[test]
    fn a_window_paste_from_this_process_takes_the_best_form_and_clears_only_its_own_copy() {
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(9);
        clipboard.hold(vec![
            ("text/plain".to_owned(), b"/a".to_vec()),
            ("text/uri-list".to_owned(), b"file:///a\r\n".to_vec()),
        ]);
        let files = Want::new(&["text/uri-list"], 1024);
        assert!(clipboard.paste_for_window(files));
        settle(&mut clipboard);
        let pasted = clipboard
            .take_pasted()
            .expect("a paste arrived")
            .expect("and brought something");
        assert_eq!(pasted.format, "text/uri-list");
        assert_eq!(pasted.bytes, b"file:///a\r\n");

        clipboard.copy("newer".to_owned());
        clipboard.clear(&pasted);
        assert!(
            clipboard.held(MIME).is_some(),
            "a newer copy is left where it is"
        );
        assert!(clipboard.paste_for_window(Want::TEXT));
        settle(&mut clipboard);
        let newer = clipboard.take_pasted().expect("a paste").expect("text");
        clipboard.clear(&newer);
        assert!(clipboard.held(MIME).is_none(), "the copy it read is taken");
        assert!(
            !clipboard.paste_for_window(Want::TEXT),
            "and nothing is left"
        );
    }

    #[test]
    fn a_drop_held_by_this_process_is_read_in_the_form_the_window_wants() {
        let mut clipboard = Clipboard::in_process();
        let payloads = vec![
            ("text/plain".to_owned(), b"/a".to_vec()),
            ("text/uri-list".to_owned(), b"file:///a\r\n".to_vec()),
        ];
        assert!(!clipboard.read_held_drop(&payloads, Want::new(&[PICTURE], 1024)));
        assert!(clipboard.read_held_drop(&payloads, Want::new(&["text/uri-list"], 1024)));
        settle(&mut clipboard);
        assert_eq!(
            clipboard.take_dropped(),
            Some(Ok(Received::new(
                "text/uri-list",
                b"file:///a\r\n".to_vec()
            )))
        );
    }
    const COMPANION: &str = "application/x-kde-cutselection";
    const PAIRED: &[Want] = &[
        Want::new(&[COMPANION], 8),
        Want::new(&["text/uri-list"], 1024),
    ];

    fn finish_paired(clipboard: &mut Clipboard) -> Result<Received, PasteFailure> {
        let now = seeddesk_ui::clock::behaviour();
        for _ in 0..8 {
            clipboard.poll(now);
            if let Some(result) = clipboard.take_pasted() {
                return result;
            }
        }
        panic!("controlled transfer did not finish");
    }

    #[test]
    fn companions_finish_atomically_with_one_source_receipt_and_no_duplicate_primary() {
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        clipboard.hold(vec![
            ("text/uri-list".into(), b"file:///a".to_vec()),
            (COMPANION.into(), b"1".to_vec()),
        ]);
        assert!(
            clipboard.paste_for_window_with_companions(Want::new(&["text/uri-list"], 1024), PAIRED)
        );
        assert!(clipboard.busy());
        assert_eq!(clipboard.writing.len(), 2);
        let received = finish_paired(&mut clipboard).unwrap();
        assert_eq!(received.bytes, b"file:///a");
        assert_eq!(received.companion(COMPANION), Some(b"1".as_slice()));
        assert_eq!(received.companions.len(), 1);
        clipboard.clear(&received);
        assert!(clipboard.held_formats().is_empty());
    }

    #[test]
    fn paired_reads_discard_replaced_sources_and_offered_but_failed_metadata() {
        let mut clipboard = Clipboard::in_process();
        clipboard.hold(vec![
            ("text/uri-list".into(), b"file:///a".to_vec()),
            (COMPANION.into(), b"123456789".to_vec()),
        ]);
        assert!(
            clipboard.paste_for_window_with_companions(Want::new(&["text/uri-list"], 1024), PAIRED)
        );
        assert_eq!(finish_paired(&mut clipboard), Err(PasteFailure::TooLong));
        clipboard.hold(vec![
            ("text/uri-list".into(), b"file:///old".to_vec()),
            (COMPANION.into(), b"1".to_vec()),
        ]);
        assert!(
            clipboard.paste_for_window_with_companions(Want::new(&["text/uri-list"], 1024), PAIRED)
        );
        clipboard.hold(vec![("text/uri-list".into(), b"file:///new".to_vec())]);
        assert_eq!(finish_paired(&mut clipboard), Err(PasteFailure::Unreadable));
        assert!(
            clipboard.paste_for_window_with_companions(Want::new(&["text/uri-list"], 1024), PAIRED)
        );
        let received = finish_paired(&mut clipboard).unwrap();
        assert_eq!(received.bytes, b"file:///new");
        assert_eq!(received.companion(COMPANION), None);
    }

    #[test]
    fn a_new_window_paste_cancels_all_old_companion_readers() {
        let mut clipboard = Clipboard::in_process();
        clipboard.hold(vec![
            ("text/uri-list".into(), b"file:///a".to_vec()),
            (COMPANION.into(), b"1".to_vec()),
        ]);
        assert!(
            clipboard.paste_for_window_with_companions(Want::new(&["text/uri-list"], 1024), PAIRED)
        );
        clipboard.hold(vec![(MIME.into(), b"new text".to_vec())]);
        assert!(clipboard.paste_for_window(Want::TEXT));
        assert!(clipboard.multipart.is_none());
        let received = finish_paired(&mut clipboard).unwrap();
        assert_eq!(received.bytes, b"new text");
        assert!(received.companions.is_empty());
    }

    fn multipart_fixture(primary_selection: Option<Selection>) -> (Multipart, Vec<(usize, usize)>) {
        let mut primary = Received::new(MIME, b"private-primary".to_vec());
        let mut companion = Received::new(COMPANION, b"private-companion".to_vec());
        companion
            .companions
            .push(Received::new(MIME, b"private-nested-companion".to_vec()));
        primary.companions.push(companion);
        let regions = owned_regions(&primary);
        let (mut reading, writer) = incoming(None);
        reading.bytes = std::mem::take(&mut primary.bytes);
        drop(writer); // EOF transfers Reading's exact allocation into Received.
        let mut parts = vec![MultipartPart {
            reading: Some(Incoming {
                reading,
                format: primary.format,
                selection: primary_selection,
            }),
            x11: None,
            received: None,
        }];
        parts.extend(
            primary
                .companions
                .into_iter()
                .map(|received| MultipartPart {
                    reading: None,
                    x11: None,
                    received: Some(received),
                }),
        );
        (
            Multipart {
                selection: Selection::Held(1),
                parts,
                x11: None,
                x11_companions: None,
            },
            regions,
        )
    }

    #[test]
    fn a_mismatched_multipart_receipt_wipes_transferred_bytes_and_retained_companions() {
        for selection in [None, Some(Selection::Held(2))] {
            let (mut batch, regions) = multipart_fixture(selection);
            let now = batch.parts[0].reading.as_ref().unwrap().reading.started;
            let (result, observed) = capture_wipes(|| {
                let result = batch.turn(now);
                assert!(batch.parts[0].reading.is_none());
                drop(batch);
                result
            });
            assert_eq!(result, Some(Err(PasteFailure::Unreadable)));
            assert_wiped(&regions, &observed);
        }
    }

    #[test]
    fn the_final_selection_check_wipes_stale_batches_and_preserves_current_ownership() {
        for final_current in [false, true] {
            let (batch, regions) = multipart_fixture(Some(Selection::Held(1)));
            let now = batch.parts[0].reading.as_ref().unwrap().reading.started;
            let mut clipboard = Clipboard::in_process();
            clipboard.hold(vec![(MIME.into(), b"current-source".to_vec())]);
            assert!(clipboard.multipart_selection_is_current(&batch.selection, false));
            clipboard.multipart = Some(batch);
            // Only the final recheck is injected: source replacement between
            // the two real poll branches needs no X server or scheduling race.
            clipboard.final_multipart_selection = Some(final_current);
            let ((field, result, busy), observed) = capture_wipes(|| {
                let field = clipboard.poll(now);
                let result = clipboard.take_pasted();
                let busy = clipboard.busy();
                drop(clipboard);
                (field, result, busy)
            });
            assert!(field.is_none());
            assert!(!busy);
            if final_current {
                let received = result.unwrap().unwrap();
                assert!(observed.is_empty());
                assert_eq!(owned_regions(&received), regions);
                assert_eq!(received.bytes, b"private-primary");
                assert_eq!(received.companions[0].bytes, b"private-companion");
                assert_eq!(
                    received.companions[0].companions[0].bytes,
                    b"private-nested-companion"
                );
                assert_eq!(received.selection, Some(Selection::Held(1)));
            } else {
                assert_eq!(result, Some(Err(PasteFailure::Unreadable)));
                assert_wiped(&regions, &observed);
            }
        }
    }

    #[test]
    fn transport_scratch_is_wiped_without_copying_successful_payloads() {
        let mut bytes = b"private-fixture".to_vec();
        {
            let _scratch = ReadScratch(bytes.as_mut_slice());
        }
        assert!(bytes.iter().all(|byte| *byte == 0));
        let bytes = b"owned-success".to_vec();
        let pointer = bytes.as_ptr();
        let result = ReadScratch(bytes).into_bytes();
        assert_eq!(result.as_ptr(), pointer);
        assert_eq!(result, b"owned-success");
        let debug = format!("{:?}", Received::new(MIME, b"private-fixture".to_vec()));
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("[112, 114, 105"));
    }

    fn long_file_list() -> Vec<u8> {
        let mut list = Vec::new();
        let mut index = 0;
        while list.len() <= 3 * MAX_FILE_LIST_BYTES {
            list.extend_from_slice(
                format!("file:///home/somebody/{index:08}%20notes.txt\r\n").as_bytes(),
            );
            index += 1;
        }
        list
    }

    /// Turn until nothing is under way, however many turns a long transfer
    /// within this process takes: its pipes hold one ordinary pipe's worth.
    fn settle_long(clipboard: &mut Clipboard) {
        let now = seeddesk_ui::clock::behaviour();
        for _ in 0..4096 {
            clipboard.poll(now);
            if !clipboard.busy() {
                return;
            }
        }
        panic!("a long transfer within this process never finished");
    }

    #[test]
    fn content_arrives_in_reserved_pieces_that_never_move_and_keeps_its_receipt() {
        let list = long_file_list();
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        assert!(clipboard.copy_as(vec![("text/uri-list", list.clone())]));
        let want = Want::content(&["text/uri-list"]);
        assert!(!want.is_bounded() && want.is_content());
        assert!(clipboard.paste_for_window(want));
        let now = clipboard.window.as_ref().unwrap().reading.started;
        let mut first_piece = None;
        let mut turns = 0;
        while clipboard.busy() {
            turns += 1;
            assert!(turns < 4096, "the paste never finished");
            clipboard.poll(now);
            let Some(reading) = clipboard.window.as_ref().map(|window| &window.reading) else {
                continue;
            };
            assert!(
                reading.bytes.is_empty(),
                "content is never kept as one buffer"
            );
            let content = reading.content.as_ref().expect("content is kept in pieces");
            assert!(content
                .pieces
                .iter()
                .all(|piece| piece.len() <= CONTENT_PIECE && piece.capacity() >= CONTENT_PIECE));
            if let Some(first) = content.pieces.first() {
                let at = first.as_ptr();
                assert_eq!(
                    *first_piece.get_or_insert(at),
                    at,
                    "what arrived never moves"
                );
            }
        }
        let received = clipboard.take_pasted().unwrap().unwrap();
        assert!(received.is_content());
        assert!(received.bytes.is_empty());
        let ContentReceived {
            format,
            content,
            companions,
            receipt,
        } = received.into_content();
        assert_eq!(format, "text/uri-list");
        assert!(companions.is_empty());
        assert_eq!(content.len(), list.len());
        assert_eq!(content.pieces().count(), list.len().div_ceil(CONTENT_PIECE));
        assert_eq!(
            content.pieces().next().map(<[u8]>::as_ptr),
            first_piece,
            "the pieces are handed over as they arrived"
        );
        assert_eq!(&*content.try_contiguous().unwrap(), list.as_slice());

        assert!(clipboard.copy("newer".to_owned()));
        clipboard.clear_receipt(&receipt);
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"newer"[..]));
        assert!(clipboard.paste_for_window(Want::TEXT));
        settle_long(&mut clipboard);
        let newer = clipboard.take_pasted().unwrap().unwrap();
        let receipt = newer.receipt();
        drop(newer);
        clipboard.clear_receipt(&receipt);
        assert!(clipboard.held_formats().is_empty());
    }

    #[test]
    fn admitted_content_refuses_only_failed_allocation_and_bounded_reads_keep_their_limit() {
        let mut clipboard = Clipboard::default();
        let now = seeddesk_ui::clock::behaviour();
        let mut writer = paste_for_window_into(&mut clipboard, Want::new(&["text/uri-list"], 8));
        writer.write_all(b"file:///a\r\n").unwrap();
        clipboard.poll(now);
        assert_eq!(clipboard.take_pasted(), Some(Err(PasteFailure::TooLong)));

        let mut writer = drop_into(&mut clipboard, Want::content(&["text/uri-list"]));
        writer.set_nonblocking(true).unwrap();
        let dropped = vec![b'x'; 2 * CONTENT_PIECE + 5];
        let mut written = 0;
        while written < dropped.len() {
            match writer.write(&dropped[written..]) {
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            clipboard.poll(now);
        }
        drop(writer);
        clipboard.poll(now);
        let received = clipboard.take_dropped().unwrap().unwrap();
        assert_eq!(
            received.receipt(),
            SelectionReceipt::default(),
            "a drop names no selection"
        );
        assert_eq!(
            received.into_content().content,
            ContentBytes::from_vec(dropped)
        );

        let mut writer = paste_for_window_into(&mut clipboard, Want::content(&["text/uri-list"]));
        clipboard.window.as_mut().unwrap().reading.refuse_allocation = true;
        writer.write_all(b"file:///a\r\n").unwrap();
        clipboard.poll(now);
        assert_eq!(
            clipboard.take_pasted(),
            Some(Err(PasteFailure::TooLong)),
            "for content, too long means there was not enough memory"
        );
        assert!(!clipboard.busy());
    }

    #[test]
    fn content_pieces_split_anywhere_and_read_back_as_the_same_bytes() {
        let bytes: Vec<u8> = (0..3 * CONTENT_PIECE + 17)
            .map(|at| (at % 251) as u8)
            .collect();
        for split in [
            1,
            CONTENT_PIECE - 1,
            CONTENT_PIECE,
            CONTENT_PIECE + 1,
            2 * CONTENT_PIECE + 3,
        ] {
            let mut content = ContentBytes::new();
            for chunk in bytes.chunks(split) {
                content.try_append(chunk).unwrap();
            }
            assert_eq!(content.len(), bytes.len());
            assert!(content.pieces().all(|piece| piece.len() <= CONTENT_PIECE));
            assert_eq!(
                content.pieces().count(),
                bytes.len().div_ceil(CONTENT_PIECE)
            );
            assert_eq!(content, ContentBytes::from_vec(bytes.clone()));
            assert_eq!(&*content.try_contiguous().unwrap(), bytes.as_slice());
        }
        let one = ContentBytes::from_vec(b"whole".to_vec());
        let at = one.pieces().next().unwrap().as_ptr();
        assert_eq!(
            one.try_contiguous().unwrap().as_ptr(),
            at,
            "one piece is handed over as it is"
        );
        assert!(ContentBytes::new().try_contiguous().unwrap().is_empty());
        assert!(ContentBytes::from_vec(Vec::new()).is_empty());
        let mut full = ContentBytes::new();
        full.length = usize::MAX;
        assert_eq!(full.try_append(b"x"), Err(OutOfMemory));
        assert_eq!(full.try_append(b""), Ok(()), "nothing more always fits");
        let debug = format!("{:?}", ContentBytes::from_vec(b"private".to_vec()));
        assert!(!debug.contains("112"));
    }

    #[test]
    fn content_companions_arrive_in_pieces_from_the_same_selection() {
        const COPIED: &str = "x-special/gnome-copied-files";
        const CONTENT_COMPANIONS: &[Want] = &[
            Want::unbounded(&[COMPANION]),
            Want::content(&["text/uri-list"]),
        ];
        let list = long_file_list();
        let mut copied = b"cut\n".to_vec();
        copied.extend_from_slice(&list);
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        clipboard.hold(vec![
            (COPIED.into(), copied.clone()),
            ("text/uri-list".into(), list.clone()),
            (COMPANION.into(), b"1".to_vec()),
        ]);
        assert!(clipboard
            .paste_for_window_with_companions(Want::content(&[COPIED]), CONTENT_COMPANIONS));
        let now = seeddesk_ui::clock::behaviour();
        let mut received = None;
        for _ in 0..4096 {
            clipboard.poll(now);
            received = clipboard.take_pasted();
            if received.is_some() {
                break;
            }
        }
        let received = received.expect("the paste finished").unwrap();
        assert!(received.is_content());
        let received = received.into_content();
        assert_eq!(received.format, COPIED);
        assert_eq!(received.content, ContentBytes::from_vec(copied));
        assert_eq!(
            received.companion("text/uri-list"),
            Some(&ContentBytes::from_vec(list))
        );
        assert_eq!(
            received.companion(COMPANION),
            Some(&ContentBytes::from_vec(b"1".to_vec()))
        );
        clipboard.clear_receipt(&received.receipt);
        assert!(clipboard.held_formats().is_empty());
    }

    #[test]
    fn a_content_drop_held_by_this_process_is_read_in_pieces() {
        let list = long_file_list();
        let mut clipboard = Clipboard::in_process();
        let payloads = vec![
            ("text/plain".to_owned(), b"/a".to_vec()),
            ("text/uri-list".to_owned(), list.clone()),
        ];
        assert!(clipboard.read_held_drop(&payloads, Want::content(&["text/uri-list"])));
        settle_long(&mut clipboard);
        let dropped = clipboard.take_dropped().unwrap().unwrap();
        assert!(dropped.is_content());
        let dropped = dropped.into_content();
        assert_eq!(dropped.format, "text/uri-list");
        assert_eq!(dropped.content, ContentBytes::from_vec(list));
    }

    #[test]
    fn bounded_bytes_become_content_without_copying() {
        let received = Received::new("text/uri-list", b"file:///a\r\n".to_vec());
        let at = received.bytes.as_ptr();
        assert!(!received.is_content());
        let content = received.into_content();
        assert_eq!(content.content.pieces().next().unwrap().as_ptr(), at);
        assert_eq!(content.receipt, SelectionReceipt::default());
        let debug = format!("{content:?}");
        assert!(!debug.contains("102, 105"));
    }

    #[test]
    fn prepared_text_is_one_moved_storage_in_every_text_form() {
        let text = "1, 2, 3".repeat(1000);
        let moved = text.clone();
        let at = moved.as_ptr();
        let prepared = PreparedContent::prepare_text(moved).unwrap();
        assert_eq!(prepared.formats().collect::<Vec<_>>(), TYPES);
        for format in TYPES {
            let payload = prepared.payload(format).unwrap();
            assert_eq!(payload, text.as_bytes());
            assert_eq!(payload.as_ptr(), at, "{format} hands over the moved bytes");
        }
        assert_eq!(
            PreparedContent::prepare_text(String::new()).unwrap_err(),
            PrepareFailure::Unofferable,
            "an empty copy leaves the clipboard as it was, as copy does"
        );
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(4);
        let intent = clipboard.intend_copy().unwrap();
        assert!(clipboard.offer_prepared(intent, prepared));
        let held = clipboard.in_process.as_ref().unwrap();
        for format in TYPES {
            assert_eq!(&held.payload(format).unwrap().1[..], text.as_bytes());
        }
    }

    #[test]
    fn prepared_content_moves_only_shared_handles_and_shares_equal_forms() {
        let list = long_file_list();
        let text = b"file:///a".to_vec();
        let encoded = list.clone();
        let encoded_at = encoded.as_ptr();
        let prepared = PreparedContent::prepare(vec![
            ("text/uri-list", encoded),
            (MIME, text.clone()),
            ("text/plain", text),
        ])
        .unwrap();
        assert_eq!(
            prepared.payload("text/uri-list").unwrap().as_ptr(),
            encoded_at,
            "preparing content moves its vector without a content-sized allocation"
        );
        assert_eq!(
            prepared.formats().collect::<Vec<_>>(),
            ["text/uri-list", MIME, "text/plain"]
        );
        assert_eq!(prepared.payload("text/plain"), Some(&b"file:///a"[..]));
        assert!(
            prepared.payloads[1].1.as_ptr() == prepared.payloads[2].1.as_ptr(),
            "forms with the same bytes share one storage"
        );
        let handles: Vec<*const u8> = prepared
            .payloads
            .iter()
            .map(|(_, bytes)| bytes.as_ptr())
            .collect();
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(4);
        let intent = clipboard.intend_copy().unwrap();
        assert!(clipboard.offer_prepared(intent, prepared));
        for (format, at) in ["text/uri-list", MIME, "text/plain"]
            .into_iter()
            .zip(handles)
        {
            assert_eq!(
                clipboard
                    .in_process
                    .as_ref()
                    .unwrap()
                    .payload(format)
                    .unwrap()
                    .1
                    .as_ptr(),
                at,
                "{format} was handed over, not copied"
            );
        }
        assert_eq!(
            clipboard.held("text/uri-list").as_deref(),
            Some(list.as_slice())
        );
        assert_eq!(
            PreparedContent::prepare(Vec::new()).unwrap_err(),
            PrepareFailure::Unofferable
        );
        assert_eq!(
            PreparedContent::prepare(vec![("text/uri-list ", vec![1])]).unwrap_err(),
            PrepareFailure::Unofferable
        );
    }

    #[test]
    fn a_late_prepared_copy_keeps_its_own_input_and_never_replaces_a_newer_copy() {
        let prepare =
            |text: &[u8]| PreparedContent::prepare(vec![("text/uri-list", text.to_vec())]).unwrap();
        let mut clipboard = Clipboard::in_process();
        assert_eq!(
            clipboard.intend_copy(),
            None,
            "a copy names the input that asked for it"
        );
        clipboard.serial(5);
        let intent = clipboard.intend_copy().unwrap();
        // No input is current any more when the copy is ready: it is still
        // offered under the input that asked for it.
        clipboard.serial(0);
        assert!(clipboard.offer_prepared(intent, prepare(b"file:///a")));
        assert_eq!(
            clipboard.held("text/uri-list").as_deref(),
            Some(&b"file:///a"[..])
        );

        clipboard.serial(6);
        let earlier = clipboard.intend_copy().unwrap();
        assert!(clipboard.copy("newer".to_owned()));
        assert!(!clipboard.offer_prepared(earlier, prepare(b"file:///b")));
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"newer"[..]));

        let first = clipboard.intend_copy().unwrap();
        let second = clipboard.intend_copy().unwrap();
        assert!(!clipboard.offer_prepared(first, prepare(b"file:///c")));
        assert!(clipboard.offer_prepared(second.clone(), prepare(b"file:///d")));
        assert!(!clipboard.offer_prepared(second, prepare(b"file:///e")));
        assert_eq!(
            clipboard.held("text/uri-list").as_deref(),
            Some(&b"file:///d"[..])
        );

        let late = clipboard.intend_copy().unwrap();
        clipboard.hold(vec![(MIME.to_owned(), b"theirs".to_vec())]);
        assert!(!clipboard.offer_prepared(late, prepare(b"file:///f")));
        assert_eq!(clipboard.held(MIME).as_deref(), Some(&b"theirs"[..]));
    }
    #[test]
    fn prepared_copy_authority_belongs_to_one_clipboard() {
        let mut source = Clipboard::in_process();
        let mut other = Clipboard::in_process();
        source.serial(7);
        other.serial(7);
        let intent = source.intend_copy().unwrap();
        let _other_intent = other.intend_copy().unwrap();
        let prepared =
            PreparedContent::prepare(vec![("text/uri-list", b"file:///a".to_vec())]).unwrap();
        assert!(!other.offer_prepared(intent.clone(), prepared));
        let prepared =
            PreparedContent::prepare(vec![("text/uri-list", b"file:///b".to_vec())]).unwrap();
        source.serial(99);
        assert!(
            source.offer_prepared(intent, prepared),
            "a later unrelated input does not replace the captured input"
        );
        source.copies = u64::MAX;
        assert!(source.intend_copy().is_none(), "copy identity never wraps");
    }

    #[test]
    fn appending_to_existing_content_never_moves_the_original_vector() {
        let bytes = b"file:///a".to_vec();
        let at = bytes.as_ptr();
        let mut content = ContentBytes::from_vec(bytes);
        content.try_append(b"\nfile:///b").unwrap();
        assert_eq!(content.pieces().next().unwrap().as_ptr(), at);
        assert_eq!(&*content.try_contiguous().unwrap(), b"file:///a\nfile:///b");
    }

    #[test]
    fn cleanup_admission_refuses_cold_start_without_consuming_capacity() {
        let admission = ContentAdmission::isolated();
        assert_eq!(
            ContentBytes::transport_on(&admission, crate::retirement::refused_ready_for_test())
                .unwrap_err(),
            PasteFailure::Unreadable,
        );
        assert_eq!(
            PreparedContent::prepare_on(
                vec![(MIME, b"copy".to_vec())],
                &admission,
                crate::retirement::refused_ready_for_test()
            )
            .unwrap_err(),
            PrepareFailure::Unavailable,
        );
        assert!(ContentRetirement::acquire_on(
            &admission,
            crate::retirement::refused_ready_for_test()
        )
        .is_none());
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn cancelled_and_discarded_content_keeps_all_eight_permits_until_worker_cleanup() {
        let held = crate::retirement::hold_for_test();
        let admission = ContentAdmission::isolated();
        let mut clipboard = Clipboard::in_process();
        clipboard.content_admission = admission.clone();
        let mut observations = Vec::new();
        let bytes = vec![b'x'; 2 * CONTENT_PIECE + 1];
        for index in 0..ContentAdmission::LIMIT {
            let (reading, _writer) = incoming(None);
            let mut reading = reading
                .content_mode(Want::content(&[MIME]), &admission)
                .unwrap();
            observations.push(reading.content.as_mut().unwrap().observe_cleanup_for_test());
            reading.store(&bytes).unwrap();
            match index % 4 {
                0 => {
                    clipboard.reading = Some(FieldPaste {
                        reading,
                        token: (1, 2),
                    });
                    clipboard.cancel_paste();
                }
                1 => {
                    clipboard.window = Some(Incoming {
                        reading,
                        format: MIME,
                        selection: None,
                    });
                    assert!(!clipboard.paste_for_window(Want::content(&[MIME])));
                }
                2 => {
                    let now = reading.started + DEADLINE;
                    clipboard.window = Some(Incoming {
                        reading,
                        format: MIME,
                        selection: None,
                    });
                    clipboard.poll(now);
                    assert_eq!(clipboard.take_pasted(), Some(Err(PasteFailure::Unreadable)));
                }
                _ => {
                    let Arrival::Content(content) = reading.arrived() else {
                        panic!("content arrived")
                    };
                    let mut received = Received {
                        format: MIME,
                        bytes: Vec::new(),
                        selection: None,
                        companions: Vec::new(),
                        content: Some(content),
                    };
                    // Both explicit cancellation and eventual Drop visit this
                    // carrier; only its first visit may enqueue cleanup.
                    wipe_received(&mut received);
                    clipboard.pasted = Some(Ok(received));
                    discard_received(&mut clipboard.pasted);
                }
            }
        }
        assert!(
            observations.iter().all(|events| events.try_recv().is_err()),
            "all cancellation calls returned while the cleanup worker is held"
        );
        assert_eq!(
            admission.0.load(std::sync::atomic::Ordering::Acquire),
            ContentAdmission::LIMIT
        );
        assert_eq!(
            ContentBytes::transport(&admission).unwrap_err(),
            PasteFailure::Unreadable
        );
        assert_eq!(
            PreparedContent::prepare_on(
                vec![(MIME, vec![1])],
                &admission,
                crate::retirement::ready()
            )
            .unwrap_err(),
            PrepareFailure::Unavailable
        );
        drop(held);
        crate::retirement::finish_retirements_for_test();
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
        for events in observations {
            let observation = events.recv().unwrap();
            assert_eq!(observation.length, bytes.len());
            assert!(observation.zeroed);
            assert_ne!(observation.thread, std::thread::current().id());
            assert!(events.try_recv().is_err(), "one wipe per content carrier");
        }
        drop(ContentBytes::transport(&admission).unwrap());
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn stale_and_replaced_prepared_bundles_retire_after_the_last_source_or_writer_alias() {
        let admission = ContentAdmission::isolated();
        let prepare = || {
            let prepared = PreparedContent::prepare_on(
                vec![
                    (MIME, vec![b'x'; CONTENT_PIECE + 1]),
                    ("text/plain", vec![b'x'; CONTENT_PIECE + 1]),
                ],
                &admission,
                crate::retirement::ready(),
            )
            .unwrap();
            let Payload::Content(bundle, _) = &prepared.payloads[0].1 else {
                panic!("prepared bundle")
            };
            let (sent, observed) = std::sync::mpsc::channel();
            *bundle.permit.as_ref().unwrap().observed.lock().unwrap() = Some(sent);
            (prepared, observed)
        };
        let held = crate::retirement::hold_for_test();
        let mut clipboard = Clipboard::in_process();
        clipboard.serial(1);
        let stale = clipboard.intend_copy().unwrap();
        let current = clipboard.intend_copy().unwrap();
        let (prepared, stale_events) = prepare();
        assert!(!clipboard.offer_prepared(stale, prepared));
        let (prepared, replaced_events) = prepare();
        let at = prepared.payloads[0].1.as_ptr();
        assert_eq!(
            at,
            prepared.payloads[1].1.as_ptr(),
            "identical forms share the original vector"
        );
        assert!(clipboard.offer_prepared(current, prepared));
        let source = clipboard
            .in_process
            .as_ref()
            .unwrap()
            .payload(MIME)
            .unwrap()
            .1;
        assert_eq!(source.as_ptr(), at);
        let (reader, _writer) = UnixStream::pair().unwrap();
        clipboard.writing.push(Writing {
            file: File::from(OwnedFd::from(reader)),
            bytes: source,
            position: 0,
            started: seeddesk_ui::clock::behaviour(),
        });
        assert!(clipboard.copy("replacement".to_owned()));
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 2);
        assert!(stale_events.try_recv().is_err() && replaced_events.try_recv().is_err());
        drop(held);
        crate::retirement::finish_retirements_for_test();
        let stale = stale_events.recv().unwrap();
        assert!(stale.zeroed && stale.length == CONTENT_PIECE + 1);
        assert_ne!(stale.thread, std::thread::current().id());
        assert_eq!(
            admission.0.load(std::sync::atomic::Ordering::Acquire),
            1,
            "the pending writer still owns the original bundle"
        );
        assert!(replaced_events.try_recv().is_err());
        clipboard.writing.clear();
        crate::retirement::finish_retirements_for_test();
        let replaced = replaced_events.recv().unwrap();
        assert!(replaced.zeroed && replaced.length == CONTENT_PIECE + 1);
        assert_ne!(replaced.thread, std::thread::current().id());
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
        assert!(stale_events.try_recv().is_err() && replaced_events.try_recv().is_err());
    }

    #[test]
    fn sharing_raw_cleanup_retains_one_slot_until_the_last_alias() {
        let admission = ContentAdmission::isolated();
        let raw = ContentRetirement::acquire_on(&admission, crate::retirement::ready()).unwrap();
        let shared = raw.into_shared();
        let alias = shared.clone();
        let others: Vec<_> = (1..ContentAdmission::LIMIT)
            .map(|_| ContentRetirement::acquire_on(&admission, crate::retirement::ready()).unwrap())
            .collect();
        assert!(ContentRetirement::acquire_on(&admission, crate::retirement::ready()).is_none());
        drop(shared);
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 8);
        drop(alias);
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 7);
        drop(others);
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn shared_raw_cleanup_holds_capacity_through_every_actual_value_drop() {
        struct Raw {
            admission: ContentAdmission,
            observed: std::sync::mpsc::Sender<(usize, std::thread::ThreadId)>,
        }
        impl Drop for Raw {
            fn drop(&mut self) {
                self.observed
                    .send((
                        self.admission.0.load(std::sync::atomic::Ordering::Acquire),
                        std::thread::current().id(),
                    ))
                    .unwrap();
            }
        }
        let admission = ContentAdmission::isolated();
        let custody = ContentRetirement::acquire_on(&admission, crate::retirement::ready())
            .unwrap()
            .into_shared();
        let (sent, received) = std::sync::mpsc::channel();
        let raw = || Raw {
            admission: admission.clone(),
            observed: sent.clone(),
        };
        let held = crate::retirement::hold_for_test();
        custody.clone().retire(raw());
        custody.clone().retire(raw());
        assert!(received.try_recv().is_err());
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 1);
        drop(held);
        crate::retirement::finish_retirements_for_test();
        for _ in 0..2 {
            let (active, thread) = received.recv().unwrap();
            assert_eq!(active, 1);
            assert_ne!(thread, std::thread::current().id());
        }
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 1);
        custody.retire(raw());
        crate::retirement::finish_retirements_for_test();
        let (active, thread) = received.recv().unwrap();
        assert_eq!(active, 1, "last value drops before its reservation");
        assert_ne!(thread, std::thread::current().id());
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn raw_job_custody_uses_the_same_eight_slots_until_actual_resource_drop() {
        struct RawList {
            _paths: Vec<String>,
            observed: std::sync::mpsc::Sender<std::thread::ThreadId>,
        }
        impl Drop for RawList {
            fn drop(&mut self) {
                let _ = self.observed.send(std::thread::current().id());
            }
        }
        let admission = ContentAdmission::isolated();
        let held = crate::retirement::hold_for_test();
        let (sent, received) = std::sync::mpsc::channel();
        for _ in 0..ContentAdmission::LIMIT {
            // Admission precedes the first raw allocation/export clone.
            let custody =
                ContentRetirement::acquire_on(&admission, crate::retirement::ready()).unwrap();
            let job = RawList {
                _paths: vec!["a".repeat(CONTENT_PIECE)],
                observed: sent.clone(),
            };
            custody.retire(job);
        }
        assert!(ContentRetirement::acquire_on(&admission, crate::retirement::ready()).is_none());
        assert_eq!(
            ContentBytes::transport(&admission).unwrap_err(),
            PasteFailure::Unreadable
        );
        assert_eq!(
            received.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        );
        assert_eq!(
            admission.0.load(std::sync::atomic::Ordering::Acquire),
            ContentAdmission::LIMIT
        );
        drop(held);
        crate::retirement::finish_retirements_for_test();
        for _ in 0..ContentAdmission::LIMIT {
            assert_ne!(received.recv().unwrap(), std::thread::current().id());
        }
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
        let custody =
            ContentRetirement::acquire_on(&admission, crate::retirement::ready()).unwrap();
        drop(custody);
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn flattening_moves_cleanup_custody_through_the_final_buffer_wipe() {
        let admission = ContentAdmission::isolated();
        let held = crate::retirement::hold_for_test();
        let mut observations = Vec::new();
        for length in [CONTENT_PIECE, CONTENT_PIECE + 1] {
            let mut content = ContentBytes::transport(&admission).unwrap();
            let observed = content.observe_cleanup_for_test();
            content.try_append(&vec![b'x'; length]).unwrap();
            let whole = content.try_contiguous().unwrap();
            assert_eq!(whole.len(), length);
            assert_eq!(
                admission.0.load(std::sync::atomic::Ordering::Acquire),
                observations.len() + 1,
                "flattening retains the original reservation through the final buffer"
            );
            drop(whole);
            observations.push((length, observed));
        }
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 2);
        assert!(observations
            .iter()
            .all(|(_, events)| events.try_recv().is_err()));
        drop(held);
        crate::retirement::finish_retirements_for_test();
        for (length, events) in observations {
            let observed = events.recv().unwrap();
            assert_eq!(observed.length, length);
            assert!(observed.zeroed);
            assert_ne!(observed.thread, std::thread::current().id());
            assert!(events.try_recv().is_err());
        }
        assert_eq!(admission.0.load(std::sync::atomic::Ordering::Acquire), 0);
    }
}
