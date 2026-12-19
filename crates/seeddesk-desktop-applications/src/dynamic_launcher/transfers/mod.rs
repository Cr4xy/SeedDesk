//! Pure in-memory blob transport (RuntimeOwner is broker-attested; IDs/buffers grant no authority;
//! caller supplies monotonic ms and UUID entropy); BlobLease/ReadChunk hold memory reservations
//! until final consumption even after cancellation.
//! Only SerialState crosses frozen reload (import in successor after predecessor stops, never
//! alongside live workers); call invalidate_for_reload only after reload acceptance so rejected
//! reloads leave the pool intact.

use super::authority::{OwnerKey, RuntimeOwner};
use super::wire::{BlobKind, MAX_CHUNK_BYTES, MAX_ENTRY_BYTES, MAX_ICON_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

pub const MAX_INACTIVITY_MS: u64 = 300_000;
pub const OWNER_UPLOADS: usize = 2;
pub const OWNER_DOWNLOADS: usize = 4;
pub const OWNER_BYTES: usize = 8 * 1024 * 1024;
pub const GENERATION_UPLOADS: usize = 4;
pub const GENERATION_DOWNLOADS: usize = 16;
pub const GENERATION_BYTES: usize = 32 * 1024 * 1024;

/// Persist this small high-water mark in the frozen generation reload state.
/// It contains no caller identities, bytes, transfer IDs or authority.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SerialState {
    version: u32,
    next_serial: u64,
    last_now_ms: u64,
}

impl Default for SerialState {
    fn default() -> Self {
        Self {
            version: 1,
            next_serial: 1,
            last_now_ms: 0,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TransferId(String);

impl TransferId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub uploads: usize,
    pub downloads: usize,
    pub bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capacity {
    OwnerUploads,
    OwnerDownloads,
    OwnerBytes,
    GenerationUploads,
    GenerationDownloads,
    GenerationBytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidSerialState,
    InvalidEntropy,
    InvalidLength,
    InvalidLifetime,
    InvalidChunk,
    WrongOffset,
    OffsetOverflow,
    Overfill,
    Incomplete,
    WrongKind,
    WrongOwner,
    UnknownTransfer,
    AlreadyTaken,
    AlreadyRead,
    Cancelled,
    ClockMovedBackwards,
    DeadlineOverflow,
    SequenceExhausted,
    AllocationFailed,
    AtCapacity(Capacity),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy)]
enum Direction {
    Upload,
    Download,
}

#[derive(Default)]
struct Ledger {
    generation: Usage,
    owners: BTreeMap<OwnerKey, Usage>,
}

fn lock(ledger: &Mutex<Ledger>) -> MutexGuard<'_, Ledger> {
    ledger.lock().unwrap_or_else(|error| error.into_inner())
}

struct Reservation {
    ledger: Arc<Mutex<Ledger>>,
    owner: OwnerKey,
    direction: Direction,
    bytes: usize,
    cancelled: AtomicBool,
}

impl Reservation {
    fn reserve(
        ledger: &Arc<Mutex<Ledger>>,
        owner: &OwnerKey,
        direction: Direction,
        bytes: usize,
    ) -> Result<Arc<Self>, Failure> {
        let mut counters = lock(ledger);
        let owned = counters.owners.get(owner).copied().unwrap_or_default();
        let global = counters.generation;
        let checks = match direction {
            Direction::Upload => [
                (owned.uploads >= OWNER_UPLOADS, Capacity::OwnerUploads),
                (
                    global.uploads >= GENERATION_UPLOADS,
                    Capacity::GenerationUploads,
                ),
            ],
            Direction::Download => [
                (owned.downloads >= OWNER_DOWNLOADS, Capacity::OwnerDownloads),
                (
                    global.downloads >= GENERATION_DOWNLOADS,
                    Capacity::GenerationDownloads,
                ),
            ],
        };
        for (full, capacity) in checks {
            if full {
                return Err(Failure::AtCapacity(capacity));
            }
        }
        if bytes > OWNER_BYTES - owned.bytes {
            return Err(Failure::AtCapacity(Capacity::OwnerBytes));
        }
        if bytes > GENERATION_BYTES - global.bytes {
            return Err(Failure::AtCapacity(Capacity::GenerationBytes));
        }
        add_usage(&mut counters.generation, direction, bytes);
        add_usage(
            counters.owners.entry(owner.clone()).or_default(),
            direction,
            bytes,
        );
        Ok(Arc::new(Self {
            ledger: Arc::clone(ledger),
            owner: owner.clone(),
            direction,
            bytes,
            cancelled: AtomicBool::new(false),
        }))
    }

    fn check(&self) -> Result<(), Failure> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(Failure::Cancelled)
        } else {
            Ok(())
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

fn add_usage(usage: &mut Usage, direction: Direction, bytes: usize) {
    match direction {
        Direction::Upload => usage.uploads += 1,
        Direction::Download => usage.downloads += 1,
    }
    usage.bytes += bytes;
}

fn remove_usage(usage: &mut Usage, direction: Direction, bytes: usize) {
    match direction {
        Direction::Upload => usage.uploads -= 1,
        Direction::Download => usage.downloads -= 1,
    }
    usage.bytes -= bytes;
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut counters = lock(&self.ledger);
        remove_usage(&mut counters.generation, self.direction, self.bytes);
        if let Some(usage) = counters.owners.get_mut(&self.owner) {
            remove_usage(usage, self.direction, self.bytes);
            if *usage == Usage::default() {
                counters.owners.remove(&self.owner);
            }
        }
    }
}

// Field order matters: free bytes before dropping their reservation.
struct Buffer {
    bytes: Vec<u8>,
    reservation: Arc<Reservation>,
}

impl Buffer {
    fn new(reservation: Arc<Reservation>) -> Result<Self, Failure> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(reservation.bytes)
            .map_err(|_| Failure::AllocationFailed)?;
        Ok(Self { bytes, reservation })
    }

    fn append(&mut self, chunk: &[u8]) -> Result<(), Failure> {
        self.reservation.check()?;
        if chunk.is_empty() || chunk.len() > MAX_CHUNK_BYTES {
            return Err(Failure::InvalidChunk);
        }
        let end = self
            .bytes
            .len()
            .checked_add(chunk.len())
            .ok_or(Failure::OffsetOverflow)?;
        if end > self.reservation.bytes {
            return Err(Failure::Overfill);
        }
        self.bytes.extend_from_slice(chunk);
        Ok(())
    }
}

/// Owned worker input; no Clone or API that detaches bytes from their budget.
pub struct BlobLease {
    buffer: Arc<Buffer>,
    kind: BlobKind,
}

impl BlobLease {
    /// Cancellation cannot revoke a slice already borrowed by a running worker;
    /// that borrow retains this lease and therefore the entire reservation.
    pub fn bytes(&self) -> Result<&[u8], Failure> {
        self.buffer.reservation.check()?;
        Ok(&self.buffer.bytes)
    }

    pub fn kind(&self) -> BlobKind {
        self.kind
    }

    #[cfg(test)]
    pub fn is_cancelled(&self) -> bool {
        self.buffer.reservation.check().is_err()
    }
}

/// Download IO writes only into already reserved memory. Failed publication
/// leaves this writer owned by the worker, including its reservation.
pub struct DownloadWriter {
    id: TransferId,
    buffer: Option<Buffer>,
}

impl DownloadWriter {
    #[cfg(test)]
    pub fn transfer(&self) -> &TransferId {
        &self.id
    }

    pub fn append(&mut self, chunk: &[u8]) -> Result<(), Failure> {
        self.buffer
            .as_mut()
            .ok_or(Failure::AlreadyTaken)?
            .append(chunk)
    }

    pub fn is_cancelled(&self) -> bool {
        self.buffer
            .as_ref()
            .is_none_or(|buffer| buffer.reservation.check().is_err())
    }
}

/// A response slice retaining the output reservation until actual consumption.
pub struct ReadChunk {
    buffer: Arc<Buffer>,
    offset: u32,
    end: usize,
    done: bool,
}

impl ReadChunk {
    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn bytes(&self) -> Result<&[u8], Failure> {
        self.buffer.reservation.check()?;
        Ok(&self.buffer.bytes[self.offset as usize..self.end])
    }
}

enum State {
    Upload(Buffer),
    UploadTaken,
    DownloadPending,
    DownloadReady { buffer: Arc<Buffer>, cursor: u32 },
}

struct Entry {
    runtime: RuntimeOwner,
    kind: BlobKind,
    deadline_ms: u64,
    reservation: Weak<Reservation>,
    state: State,
}

impl Entry {
    fn same_owner(&self, runtime: &RuntimeOwner) -> Result<(), Failure> {
        if self.runtime == *runtime {
            Ok(())
        } else {
            Err(Failure::WrongOwner)
        }
    }

    fn cancel(&self) {
        if let Some(reservation) = self.reservation.upgrade() {
            reservation.cancel();
        }
    }
}

pub struct Transfers {
    serial: SerialState,
    inactivity_ms: u64,
    ledger: Arc<Mutex<Ledger>>,
    entries: BTreeMap<String, Entry>,
}

impl Transfers {
    pub fn new(serial: SerialState, inactivity_ms: u64) -> Result<Self, Failure> {
        if serial.version != 1 || serial.next_serial == 0 {
            return Err(Failure::InvalidSerialState);
        }
        if inactivity_ms == 0 || inactivity_ms > MAX_INACTIVITY_MS {
            return Err(Failure::InvalidLifetime);
        }
        Ok(Self {
            serial,
            inactivity_ms,
            ledger: Arc::new(Mutex::new(Ledger::default())),
            entries: BTreeMap::new(),
        })
    }

    pub fn serial_state(&self) -> SerialState {
        self.serial
    }

    /// Accepted reload within the same process must keep the shared ledger.
    /// Refuse a stale checkpoint before invalidating any predecessor transport.
    /// A new process instead imports the latest frozen state through new().
    #[cfg(test)]
    pub fn accept_reload(&mut self, serial: SerialState) -> Result<(), Failure> {
        if serial.version != 1 || serial.next_serial < self.serial.next_serial {
            return Err(Failure::InvalidSerialState);
        }
        if serial.last_now_ms < self.serial.last_now_ms {
            return Err(Failure::ClockMovedBackwards);
        }
        self.serial = serial;
        self.invalidate_for_reload();
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn usage(&self) -> Usage {
        lock(&self.ledger).generation
    }

    pub fn owner_usage(&self, owner: &OwnerKey) -> Usage {
        lock(&self.ledger)
            .owners
            .get(owner)
            .copied()
            .unwrap_or_default()
    }

    /// No polling or scheduled work is needed when this returns None. Dead
    /// worker markers are ignored here and removed by the next operation.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.entries
            .values()
            .filter(|entry| entry.reservation.strong_count() != 0)
            .map(|entry| entry.deadline_ms)
            .min()
    }

    pub fn expire(&mut self, now_ms: u64) -> Result<usize, Failure> {
        if now_ms < self.serial.last_now_ms {
            return Err(Failure::ClockMovedBackwards);
        }
        self.serial.last_now_ms = now_ms;
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            if entry.deadline_ms <= now_ms {
                entry.cancel();
                false
            } else {
                entry.reservation.strong_count() != 0
            }
        });
        Ok(before - self.entries.len())
    }

    fn deadline(&self, now_ms: u64) -> Result<u64, Failure> {
        now_ms
            .checked_add(self.inactivity_ms)
            .ok_or(Failure::DeadlineOverflow)
    }

    fn reserve(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        entropy: &str,
        kind: BlobKind,
        bytes: u32,
        direction: Direction,
    ) -> Result<(TransferId, Buffer, u64), Failure> {
        if !uuid_shape(entropy) {
            return Err(Failure::InvalidEntropy);
        }
        let maximum = match kind {
            BlobKind::Icon => MAX_ICON_BYTES,
            BlobKind::DesktopEntry => MAX_ENTRY_BYTES,
        };
        if bytes == 0 || bytes as usize > maximum {
            return Err(Failure::InvalidLength);
        }
        let deadline = self.deadline(now_ms)?;
        self.expire(now_ms)?;
        let next = self
            .serial
            .next_serial
            .checked_add(1)
            .ok_or(Failure::SequenceExhausted)?;
        let reservation =
            Reservation::reserve(&self.ledger, &runtime.owner, direction, bytes as usize)?;
        let buffer = Buffer::new(reservation)?;
        let id = TransferId(format!("{entropy}:{:016x}", self.serial.next_serial));
        self.serial.next_serial = next;
        Ok((id, buffer, deadline))
    }

    pub fn begin_upload(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        entropy: &str,
        kind: BlobKind,
        bytes: u32,
    ) -> Result<TransferId, Failure> {
        let (id, buffer, deadline_ms) =
            self.reserve(now_ms, runtime, entropy, kind, bytes, Direction::Upload)?;
        self.entries.insert(
            id.0.clone(),
            Entry {
                runtime: runtime.clone(),
                kind,
                deadline_ms,
                reservation: Arc::downgrade(&buffer.reservation),
                state: State::Upload(buffer),
            },
        );
        Ok(id)
    }

    pub fn upload(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        id: &str,
        offset: u32,
        chunk: &[u8],
    ) -> Result<u32, Failure> {
        let deadline = self.deadline(now_ms)?;
        self.expire(now_ms)?;
        let entry = self.entries.get_mut(id).ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        let State::Upload(buffer) = &mut entry.state else {
            return Err(Failure::AlreadyTaken);
        };
        if chunk.is_empty() || chunk.len() > MAX_CHUNK_BYTES {
            return Err(Failure::InvalidChunk);
        }
        let end = offset
            .checked_add(chunk.len() as u32)
            .ok_or(Failure::OffsetOverflow)?;
        if offset as usize != buffer.bytes.len() {
            return Err(Failure::WrongOffset);
        }
        buffer.append(chunk)?;
        entry.deadline_ms = deadline;
        Ok(end)
    }

    pub fn take_upload(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        id: &str,
        kind: BlobKind,
    ) -> Result<BlobLease, Failure> {
        let deadline = self.deadline(now_ms)?;
        self.expire(now_ms)?;
        let entry = self.entries.get_mut(id).ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        if entry.kind != kind {
            return Err(Failure::WrongKind);
        }
        let State::Upload(buffer) = &entry.state else {
            return Err(Failure::AlreadyTaken);
        };
        if buffer.bytes.len() != buffer.reservation.bytes {
            return Err(Failure::Incomplete);
        }
        let State::Upload(buffer) = std::mem::replace(&mut entry.state, State::UploadTaken) else {
            unreachable!()
        };
        entry.deadline_ms = deadline;
        Ok(BlobLease {
            buffer: Arc::new(buffer),
            kind,
        })
    }

    pub fn abort_upload(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        id: &str,
    ) -> Result<(), Failure> {
        self.expire(now_ms)?;
        let entry = self.entries.get(id).ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        if !matches!(entry.state, State::Upload(_) | State::UploadTaken) {
            return Err(Failure::WrongKind);
        }
        entry.cancel();
        self.entries.remove(id);
        Ok(())
    }

    pub fn begin_download(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        entropy: &str,
        kind: BlobKind,
        bytes: u32,
    ) -> Result<DownloadWriter, Failure> {
        let (id, buffer, deadline_ms) =
            self.reserve(now_ms, runtime, entropy, kind, bytes, Direction::Download)?;
        self.entries.insert(
            id.0.clone(),
            Entry {
                runtime: runtime.clone(),
                kind,
                deadline_ms,
                reservation: Arc::downgrade(&buffer.reservation),
                state: State::DownloadPending,
            },
        );
        Ok(DownloadWriter {
            id,
            buffer: Some(buffer),
        })
    }

    pub fn finish_download(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        writer: &mut DownloadWriter,
    ) -> Result<TransferId, Failure> {
        let deadline = self.deadline(now_ms)?;
        self.expire(now_ms)?;
        let buffer = writer.buffer.as_ref().ok_or(Failure::AlreadyTaken)?;
        buffer.reservation.check()?;
        let entry = self
            .entries
            .get_mut(writer.id.as_str())
            .ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        if !matches!(entry.state, State::DownloadPending)
            || !Weak::ptr_eq(&entry.reservation, &Arc::downgrade(&buffer.reservation))
        {
            return Err(Failure::UnknownTransfer);
        }
        if buffer.bytes.len() != buffer.reservation.bytes {
            return Err(Failure::Incomplete);
        }
        let buffer = writer.buffer.take().ok_or(Failure::AlreadyTaken)?;
        entry.state = State::DownloadReady {
            buffer: Arc::new(buffer),
            cursor: 0,
        };
        entry.deadline_ms = deadline;
        Ok(writer.id.clone())
    }

    pub fn read_blob(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        id: &str,
        offset: u32,
    ) -> Result<ReadChunk, Failure> {
        let deadline = self.deadline(now_ms)?;
        self.expire(now_ms)?;
        let entry = self.entries.get_mut(id).ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        let State::DownloadReady { buffer, cursor } = &mut entry.state else {
            return Err(Failure::Incomplete);
        };
        if *cursor != offset {
            return Err(Failure::WrongOffset);
        }
        if offset as usize == buffer.bytes.len() {
            return Err(Failure::AlreadyRead);
        }
        let end = (offset as usize)
            .checked_add(MAX_CHUNK_BYTES)
            .ok_or(Failure::OffsetOverflow)?
            .min(buffer.bytes.len());
        let chunk = ReadChunk {
            buffer: Arc::clone(buffer),
            offset,
            end,
            done: end == buffer.bytes.len(),
        };
        *cursor = end as u32;
        entry.deadline_ms = deadline;
        Ok(chunk)
    }

    /// Also permits early release to cancel a pending/partly read output.
    pub fn release_blob(
        &mut self,
        now_ms: u64,
        runtime: &RuntimeOwner,
        id: &str,
    ) -> Result<(), Failure> {
        self.expire(now_ms)?;
        let entry = self.entries.get(id).ok_or(Failure::UnknownTransfer)?;
        entry.same_owner(runtime)?;
        if !matches!(
            entry.state,
            State::DownloadPending | State::DownloadReady { .. }
        ) {
            return Err(Failure::WrongKind);
        }
        entry.cancel();
        self.entries.remove(id);
        Ok(())
    }

    /// The integration supplies the exact broker-attested owner that was lost.
    pub fn owner_lost(&mut self, now_ms: u64, runtime: &RuntimeOwner) -> Result<usize, Failure> {
        self.expire(now_ms)?;
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            if entry.runtime == *runtime {
                entry.cancel();
                false
            } else {
                true
            }
        });
        Ok(before - self.entries.len())
    }

    /// Accepted reload only. This never recreates authority or any transport ID.
    pub fn invalidate_for_reload(&mut self) {
        for entry in self.entries.values() {
            entry.cancel();
        }
        self.entries.clear();
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        self.invalidate_for_reload();
    }
}

fn uuid_shape(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

macro_rules! redacted_debug {
    ($($name:ident),+ $(,)?) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }
    )+};
}

redacted_debug!(
    Transfers,
    SerialState,
    TransferId,
    BlobLease,
    DownloadWriter,
    ReadChunk
);

#[cfg(test)]
mod tests;
