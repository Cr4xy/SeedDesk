//! Explicit QR review. The injected provider seam keeps lifecycle tests
//! deterministic. Nothing starts at idle or interprets decoded content.
use crate::{
    geom::Rect,
    image::{FloodArea, Image},
    work::Lane,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// Caller must bump selection on any selection/mask/floating change even if area is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub context: u64,
    pub revision: u64,
    pub selection: u64,
    /// None means the whole image; Some means exactly this selected box.
    pub area: Option<Rect>,
}

/// A picture floating over the one being read, which is read as it is seen: lying on it.
#[derive(Clone)]
pub struct Piece {
    pub image: Image,
    pub x: i32,
    pub y: i32,
}

impl Piece {
    /// Lay this piece's part of row `y` over `row`, whose first pixel stands at `left`.
    fn lay_over(&self, row: &mut [u32], left: i32, y: i32) {
        let Ok(line) = i32::try_from(i64::from(y) - i64::from(self.y)) else {
            return;
        };
        let Some(piece) = self.image.row(line) else {
            return;
        };
        let begins = i64::from(self.x) - i64::from(left);
        let (under, over) = (begins.max(0) as usize, (-begins).max(0) as usize);
        let over = piece.get(over..).unwrap_or_default();
        let under = row.get_mut(under..).unwrap_or_default();
        for (pixel, colour) in under.iter_mut().zip(over) {
            *pixel = crate::image::blend(*pixel, *colour, 1.0);
        }
    }
}

/// Cheap shared ownership of Paint's native pixels and optional existing mask.
/// Taking a snapshot never crops or makes another full RGBA image.
#[derive(Clone)]
pub struct Snapshot {
    source: Source,
    image: Image,
    area: Rect,
    shape: Option<Arc<FloodArea>>,
    piece: Option<Piece>,
}

impl Snapshot {
    pub fn new(
        source: Source,
        image: Image,
        shape: Option<Arc<FloodArea>>,
    ) -> Result<Self, Failure> {
        let area = source.area.unwrap_or_else(|| image.bounds());
        // Do not use Rect::right/bottom on an unvalidated input: their i32
        // sums can overflow. This validates coordinates, not content size.
        if area.x < 0
            || area.y < 0
            || area.width <= 0
            || area.height <= 0
            || i64::from(area.x) + i64::from(area.width) > i64::from(image.width())
            || i64::from(area.y) + i64::from(area.height) > i64::from(image.height())
            || shape
                .as_ref()
                .is_some_and(|shape| source.area != Some(shape.bounds()) || !shape.fits(&image))
        {
            return Err(Failure::InvalidSnapshot);
        }
        Ok(Self {
            source,
            image,
            area,
            shape,
            piece: None,
        })
    }

    pub fn under(mut self, piece: Option<Piece>) -> Self {
        self.piece = piece;
        self
    }
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// One byte per selected pixel (white behind transparency and outside a mask), allocated only
/// inside an admitted worker and dropped before replying.
/// Does not include or estimate any extra buffers allocated internally by a decoder provider.
pub struct GrayImage {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl GrayImage {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    fn from_snapshot(snapshot: &Snapshot, cancel: &Cancellation) -> Result<Self, Failure> {
        let area = snapshot.area;
        let width = usize::try_from(area.width).map_err(|_| Failure::InvalidSnapshot)?;
        let height = usize::try_from(area.height).map_err(|_| Failure::InvalidSnapshot)?;
        let count = width
            .checked_mul(height)
            .filter(|count| *count <= isize::MAX as usize)
            .ok_or(Failure::InvalidSnapshot)?;
        let mut pixels = Vec::new();
        if cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        // Refused before anything is allocated when the memory is not free,
        // which the panel says as it says any shortage of memory.
        let size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
        seeddesk_app_media::picture::memory::reserve(&mut pixels, count, size)
            .map_err(|_| Failure::NoMemory)?;
        let left = area.x as usize;
        // One row with the floating piece on it, rather than another whole picture.
        let mut laid = Vec::new();
        if snapshot.piece.is_some() {
            laid.try_reserve_exact(width)
                .map_err(|_| Failure::NoMemory)?;
        }
        for y in area.y..area.bottom() {
            if cancel.is_cancelled() {
                return Err(Failure::Cancelled);
            }
            let row = snapshot.image.row(y).ok_or(Failure::InvalidSnapshot)?;
            let mut row = &row[left..left + width];
            if let Some(piece) = &snapshot.piece {
                laid.clear();
                laid.extend_from_slice(row);
                piece.lay_over(&mut laid, area.x, y);
                row = &laid;
            }
            for (column, &pixel) in row.iter().enumerate() {
                let share = snapshot
                    .shape
                    .as_ref()
                    .map_or(255, |shape| shape.share(area.x + column as i32, y));
                let alpha = ((pixel >> 24) * u32::from(share) + 127) / 255;
                let red = (pixel >> 16) & 255;
                let green = (pixel >> 8) & 255;
                let blue = pixel & 255;
                let luma = (77 * red + 150 * green + 29 * blue + 128) >> 8;
                pixels.push(((luma * alpha + 255 * (255 - alpha) + 127) / 255) as u8);
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// A provider preserves valid text byte-for-byte, including empty text. A
/// detected code whose payload cannot be read as UTF-8 remains visibly
/// unreadable rather than being reported as no code or silently corrected.
pub use paint::qr_provider::Code;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidSnapshot,
    NoMemory,
    Cancelled,
    WorkerStopped,
    Provider(String),
}

/// The sole decoder seam. It runs only on explicit request, reads grayscale
/// without taking another image copy, and must keep all content inert. The
/// provider must cooperate with cancellation where its API permits it.
pub type Decoder = fn(&GrayImage, &Cancellation) -> Result<Vec<Code>, Failure>;

/// Allocation identity avoids wrapping counters granting old Copy authority.
#[derive(Clone, Debug)]
pub struct RequestId(Arc<()>);

impl PartialEq for RequestId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for RequestId {}

/// Captured when a Copy press starts, never reconstructed from the current row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyTarget {
    request: RequestId,
    index: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Results {
    request: RequestId,
    source: Source,
    codes: Vec<Code>,
}

impl Results {
    pub fn codes(&self) -> &[Code] {
        &self.codes
    }

    pub fn copy_target(&self, index: usize) -> Option<CopyTarget> {
        matches!(self.codes.get(index), Some(Code::Text(_))).then(|| CopyTarget {
            request: self.request.clone(),
            index,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Loading {
        request: RequestId,
        source: Source,
    },
    /// An obsolete worker still owns the one admission; only the latest
    /// explicitly requested snapshot waits behind it.
    Pending {
        request: RequestId,
        source: Source,
    },
    NoneFound {
        request: RequestId,
        source: Source,
    },
    Single(Results),
    Multiple(Results),
    Failed {
        source: Source,
        reason: Failure,
    },
    Cancelled,
}

impl State {
    fn source(&self) -> Option<Source> {
        match self {
            Self::Loading { source, .. }
            | Self::Pending { source, .. }
            | Self::NoneFound { source, .. }
            | Self::Failed { source, .. } => Some(*source),
            Self::Single(results) | Self::Multiple(results) => Some(results.source),
            Self::Idle | Self::Cancelled => None,
        }
    }
}

#[derive(Clone)]
struct Job {
    request: RequestId,
    snapshot: Snapshot,
    cancel: Cancellation,
    decode: Decoder,
}

fn decode(job: Job) -> Result<Vec<Code>, Failure> {
    let gray = GrayImage::from_snapshot(&job.snapshot, &job.cancel)?;
    if job.cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    let answer = (job.decode)(&gray, &job.cancel);
    if job.cancel.is_cancelled() {
        Err(Failure::Cancelled)
    } else {
        answer
    }
}

/// No default decoder, clipboard access, persistent history, or automatic requests; image clones
/// share Paint's immutable pixel buffer.
/// Retains at most one active worker and one latest pending snapshot, draining obsolete replies
/// before starting another worker even if the provider cannot stop.
pub struct Review {
    lane: Lane<Job, Result<Vec<Code>, Failure>>,
    decode: Decoder,
    latest: Option<(RequestId, Cancellation)>,
    state: State,
}

impl Review {
    pub fn new(decode: Decoder) -> Self {
        Self {
            lane: Lane::new(self::decode),
            decode,
            latest: None,
            state: State::Idle,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Call only for an explicit Decode action with its immutable snapshot.
    pub fn request(&mut self, snapshot: Snapshot) -> RequestId {
        self.retire_latest();
        let request = RequestId(Arc::new(()));
        let source = snapshot.source;
        let cancel = Cancellation::default();
        self.state = if self.lane.busy() {
            State::Pending {
                request: request.clone(),
                source,
            }
        } else {
            State::Loading {
                request: request.clone(),
                source,
            }
        };
        self.latest = Some((request.clone(), cancel.clone()));
        self.lane.submit(Job {
            request: request.clone(),
            snapshot,
            cancel,
            decode: self.decode,
        });
        request
    }

    fn retire_latest(&mut self) {
        if let Some((_, cancel)) = self.latest.take() {
            cancel.cancel();
        }
        self.lane.discard_pending();
    }

    /// Immediate model cancellation; never joins or waits for a decoder.
    pub fn cancel(&mut self) {
        self.retire_latest();
        self.state = State::Cancelled;
    }

    /// A changed source revokes results immediately, even before worker poll.
    pub fn clear(&mut self) {
        self.retire_latest();
        self.state = State::Idle;
    }

    /// Retire every result and pending request on document/selection change.
    /// Poll also performs this fence, and Copy independently checks it.
    pub fn observe_source(&mut self, current: Source) {
        if self.state.source().is_some_and(|source| source != current) {
            self.retire_latest();
            self.state = State::Idle;
        }
    }

    /// Whether a finite worker still needs draining, even after cancellation.
    pub fn needs_poll(&self) -> bool {
        self.lane.busy()
    }

    /// Applies at most one completion. Polling never invents a decode request.
    pub fn poll(&mut self, current: Source) {
        self.observe_source(current);
        let Some((job, answer)) = self.lane.poll() else {
            return;
        };
        if !self
            .latest
            .as_ref()
            .is_some_and(|(request, _)| *request == job.request)
        {
            if let State::Pending { request, source } = &self.state {
                self.state = State::Loading {
                    request: request.clone(),
                    source: *source,
                };
            }
            return;
        }
        self.latest = None;
        let answer = answer.unwrap_or(Err(Failure::WorkerStopped));
        self.state = match answer {
            Err(Failure::Cancelled) => State::Cancelled,
            Err(reason) => State::Failed {
                source: current,
                reason,
            },
            Ok(codes) if codes.is_empty() => State::NoneFound {
                request: job.request,
                source: current,
            },
            Ok(codes) => {
                let multiple = codes.len() > 1;
                let results = Results {
                    request: job.request,
                    source: current,
                    codes,
                };
                if multiple {
                    State::Multiple(results)
                } else {
                    State::Single(results)
                }
            }
        };
    }

    /// Only a deliberate Copy action asks for this exact stable target. It
    /// returns the complete borrowed text; the caller alone offers clipboard
    /// data. Loading, pending, cancelled, unreadable and stale targets refuse.
    pub fn text_for_copy(&self, target: &CopyTarget, current: Source) -> Option<&str> {
        let results = match &self.state {
            State::Single(results) | State::Multiple(results) => results,
            _ => return None,
        };
        if results.source != current || results.request != target.request {
            return None;
        }
        match results.codes.get(target.index) {
            Some(Code::Text(text)) => Some(text),
            _ => None,
        }
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        self.retire_latest();
    }
}

#[cfg(test)]
#[path = "qr_tests.rs"]
mod tests;
