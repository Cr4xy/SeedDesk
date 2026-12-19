//! Replay projection over bounded memory-first arenas. Text, ordinal metadata
//! and item lookup can all spill; even one message may exceed the allowance.

use super::storage::{Budget, Storage};
use super::*;
use crate::{reduce_transcript, TranscriptProjection};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, path::Path, rc::Rc};

const ROW_BYTES: u64 = 512;
const BUCKETS: u64 = 4096;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) struct Blob {
    pub start: u64,
    pub len: u64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Rows {
    pub first: u64,
    pub last: u64,
    pub count: usize,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Row {
    pub voice: u8,
    pub model: Option<AgentModel>,
    pub at: Option<u64>,
    pub head: u64,
    pub tail: u64,
    pub len: u64,
    pub next: u64,
}

impl Row {
    pub fn speaker(&self) -> Speaker {
        match self.voice {
            0 => Speaker::User,
            1 => Speaker::Agent,
            2 => Speaker::System,
            3 => Speaker::Failure,
            _ => Speaker::Instruction,
        }
    }
}

fn voice(speaker: Speaker) -> u8 {
    match speaker {
        Speaker::User => 0,
        Speaker::Agent => 1,
        Speaker::System => 2,
        Speaker::Failure => 3,
        Speaker::Instruction => 4,
    }
}

/// A memory-first projection arena. At most four unlinked files are used
/// for the whole panel when the shared allowance requires spilling.
pub(super) struct Disk {
    pub data: Storage,
    rows: Storage,
    links: Storage,
    buckets: Storage,
    budget: Rc<Budget>,
    transaction: RefCell<Option<Transaction>>,
}

struct Transaction {
    lengths: [u64; 4],
    undo_start: Option<u64>,
    undo_head: u64,
}

impl Disk {
    pub fn new(directory: &Path, limit: usize) -> Result<Self> {
        let budget = Budget::new(limit);
        let rows = Storage::new(directory, Rc::clone(&budget));
        rows.set_len(ROW_BYTES)?;
        let links = Storage::new(directory, Rc::clone(&budget));
        links.set_len(8)?;
        let buckets = Storage::new(directory, Rc::clone(&budget));
        buckets.set_len(BUCKETS * 8)?;
        Ok(Self {
            data: Storage::new(directory, Rc::clone(&budget)),
            rows,
            links,
            buckets,
            budget,
            transaction: RefCell::new(None),
        })
    }

    pub fn allowance(&self, limit: usize) -> Result<()> {
        self.budget.limit.set(limit);
        for storage in [&self.data, &self.rows, &self.links, &self.buckets] {
            if self.budget.used.get() <= limit {
                break;
            }
            storage.spill()?;
        }
        Ok(())
    }

    pub fn retained_bytes(&self) -> usize {
        self.budget.used.get()
    }

    fn read_data(&self, target: &mut [u8], at: u64) -> Result<()> {
        self.data.read_exact_at(target, at)
    }

    #[cfg(test)]
    pub fn file_identities(&self) -> Vec<(u64, u64)> {
        [&self.data, &self.rows, &self.links, &self.buckets]
            .iter()
            .filter_map(|storage| storage.identity())
            .collect()
    }
    #[cfg(test)]
    pub fn io_bytes(&self) -> (u64, u64) {
        [&self.data, &self.rows, &self.links, &self.buckets]
            .iter()
            .map(|storage| storage.io_bytes())
            .fold((0, 0), |sum, bytes| (sum.0 + bytes.0, sum.1 + bytes.1))
    }

    pub fn store(&self, bytes: &[u8]) -> Result<Blob> {
        ensure!(
            self.transaction
                .borrow()
                .as_ref()
                .is_none_or(|transaction| transaction.undo_start.is_none()),
            "search data must precede metadata publication"
        );
        let start = self.data.len();
        self.data.write_all_at(bytes, start)?;
        Ok(Blob {
            start,
            len: bytes.len() as u64,
        })
    }

    pub fn load(&self, blob: Blob) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(usize::try_from(blob.len)?)?;
        bytes.resize(usize::try_from(blob.len)?, 0);
        self.data.read_exact_at(&mut bytes, blob.start)?;
        Ok(bytes)
    }

    pub fn row(&self, at: u64) -> Result<Row> {
        let mut bytes = [0; ROW_BYTES as usize];
        self.rows.read_exact_at(&mut bytes, at)?;
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        Ok(serde_json::from_slice(&bytes[..end])?)
    }

    fn write_row(&self, at: u64, row: &Row) -> Result<()> {
        let mut bytes = [0; ROW_BYTES as usize];
        serde_json::to_writer(std::io::Cursor::new(bytes.as_mut_slice()), row)
            .context("encode search metadata")?;
        self.write_metadata(0, &bytes, at)?;
        Ok(())
    }

    fn extent(&self, blob: Blob) -> Result<u64> {
        let at = self.links.len();
        let mut bytes = [0; 24];
        bytes[8..16].copy_from_slice(&blob.start.to_le_bytes());
        bytes[16..24].copy_from_slice(&blob.len.to_le_bytes());
        self.write_metadata(1, &bytes, at)?;
        Ok(at)
    }

    /// Visit a logical message in bounded pieces, following deltas without
    /// concatenating them. A replacement points at its new text only.
    pub fn visit(&self, row: &Row, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        self.visit_while(row, |bytes| {
            visit(bytes)?;
            Ok(true)
        })
    }

    fn visit_while(&self, row: &Row, mut visit: impl FnMut(&[u8]) -> Result<bool>) -> Result<()> {
        let mut link = row.head;
        let mut bytes = [0; 64 * 1024];
        while link != 0 {
            let mut entry = [0; 24];
            self.links.read_exact_at(&mut entry, link)?;
            let number = |at| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
            link = number(0);
            let mut start = number(8);
            let mut len = number(16);
            while len > 0 {
                let count = len.min(bytes.len() as u64) as usize;
                self.read_data(&mut bytes[..count], start)?;
                if !visit(&bytes[..count])? {
                    return Ok(());
                }
                start += count as u64;
                len -= count as u64;
            }
        }
        Ok(())
    }

    pub fn portion(&self, row: &Row, range: Range<usize>) -> Result<(String, usize)> {
        let mut offset = 0;
        let mut bytes = Vec::new();
        let mut link = row.head;
        while link != 0 && offset < range.end {
            let mut entry = [0; 24];
            self.links.read_exact_at(&mut entry, link)?;
            let number = |at| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
            link = number(0);
            let len = usize::try_from(number(16))?;
            let start = range.start.saturating_sub(offset).min(len);
            let end = range.end.saturating_sub(offset).min(len);
            let begin = bytes.len();
            bytes.resize(begin + end - start, 0);
            self.read_data(&mut bytes[begin..], number(8) + start as u64)?;
            offset += len;
        }
        // Widening by three bytes lets the caller choose complete UTF-8
        // boundaries without ever retaining a whole message.
        let mut actual_start = range.start;
        while !bytes.is_empty() && bytes[0] & 0xc0 == 0x80 {
            bytes.remove(0);
            actual_start += 1;
        }
        while std::str::from_utf8(&bytes).is_err() && !bytes.is_empty() {
            bytes.pop();
        }
        Ok((String::from_utf8(bytes)?, actual_start))
    }

    fn key(chat: &str, item: &str, speaker: Speaker) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(chat.as_bytes());
        digest.update([voice(speaker)]);
        digest.update(item.as_bytes());
        digest.finalize().into()
    }

    fn position(&self, key: &[u8; 32], current: &mut dyn FnMut() -> bool) -> Result<Option<u64>> {
        let bucket = u64::from_le_bytes(key[..8].try_into().unwrap()) % BUCKETS;
        let mut pointer = [0; 8];
        self.buckets.read_exact_at(&mut pointer, bucket * 8)?;
        let mut at = u64::from_le_bytes(pointer);
        while at != 0 {
            ensure!(current(), "search was released");
            let mut entry = [0; 48];
            self.links.read_exact_at(&mut entry, at)?;
            if entry[..32] == key[..] {
                return Ok(Some(u64::from_le_bytes(entry[32..40].try_into().unwrap())));
            }
            at = u64::from_le_bytes(entry[40..48].try_into().unwrap());
        }
        Ok(None)
    }

    fn insert(&self, key: &[u8; 32], row: u64) -> Result<()> {
        let bucket = u64::from_le_bytes(key[..8].try_into().unwrap()) % BUCKETS;
        let mut entry = [0; 48];
        entry[..32].copy_from_slice(key);
        entry[32..40].copy_from_slice(&row.to_le_bytes());
        self.buckets.read_exact_at(&mut entry[40..48], bucket * 8)?;
        let at = self.links.len();
        self.write_metadata(1, &entry, at)?;
        self.write_metadata(2, &at.to_le_bytes(), bucket * 8)?;
        Ok(())
    }

    fn metadata(&self, target: usize) -> &Storage {
        [&self.rows, &self.links, &self.buckets][target]
    }

    /// Before-images share the accounted data arena, so a model-stamping
    /// record with arbitrarily many rows never needs an unbounded undo Vec.
    fn write_metadata(&self, target: usize, bytes: &[u8], at: u64) -> Result<()> {
        if let Some(transaction) = self.transaction.borrow_mut().as_mut() {
            let count = transaction.lengths[target + 1]
                .saturating_sub(at)
                .min(bytes.len() as u64) as usize;
            if count > 0 {
                let mut undo = [0; ROW_BYTES as usize + 32];
                ensure!(
                    count <= ROW_BYTES as usize,
                    "oversized search metadata overwrite"
                );
                undo[..8].copy_from_slice(&transaction.undo_head.to_le_bytes());
                undo[8..16].copy_from_slice(&(target as u64).to_le_bytes());
                undo[16..24].copy_from_slice(&at.to_le_bytes());
                undo[24..32].copy_from_slice(&(count as u64).to_le_bytes());
                self.metadata(target)
                    .read_exact_at(&mut undo[32..32 + count], at)?;
                let start = self.data.len();
                self.data.write_all_at(&undo[..32 + count], start)?;
                transaction.undo_start.get_or_insert(start);
                transaction.undo_head = start + 1;
            }
        }
        self.metadata(target).write_all_at(bytes, at)
    }

    fn rollback(&self, transaction: &Transaction) -> Result<()> {
        let mut head = transaction.undo_head;
        while head != 0 {
            let mut undo = [0; ROW_BYTES as usize + 32];
            self.data.read_exact_at(&mut undo[..32], head - 1)?;
            let number = |at| u64::from_le_bytes(undo[at..at + 8].try_into().unwrap());
            let previous = number(0);
            let target = usize::try_from(number(8))?;
            let at = number(16);
            let count = usize::try_from(number(24))?;
            ensure!(
                count <= ROW_BYTES as usize && target < 3,
                "invalid search undo metadata"
            );
            self.data
                .read_exact_at(&mut undo[32..32 + count], head - 1 + 32)?;
            self.metadata(target)
                .write_all_at(&undo[32..32 + count], at)?;
            head = previous;
        }
        for (storage, length) in [&self.data, &self.rows, &self.links, &self.buckets]
            .iter()
            .zip(transaction.lengths)
        {
            storage.truncate(length)?;
        }
        Ok(())
    }

    pub fn apply(
        &self,
        chat: &str,
        rows: &mut Rows,
        record: &TranscriptRecord,
        text: Blob,
        current: &mut dyn FnMut() -> bool,
    ) -> Result<()> {
        ensure!(
            self.transaction.borrow().is_none(),
            "nested search replay transaction"
        );
        let saved_rows = *rows;
        *self.transaction.borrow_mut() = Some(Transaction {
            lengths: [
                self.data.len(),
                self.rows.len(),
                self.links.len(),
                self.buckets.len(),
            ],
            undo_start: None,
            undo_head: 0,
        });
        let result = (|| {
            let mut projection = Projection {
                disk: self,
                chat,
                rows: &mut *rows,
                text,
                error: RefCell::new(None),
                current: RefCell::new(current),
            };
            reduce_transcript(&mut projection, record)?;
            if let Some(error) = projection.error.into_inner() {
                return Err(error);
            }
            Ok(())
        })();
        let transaction = self.transaction.borrow_mut().take().unwrap();
        let result = result.and_then(|()| {
            if let Some(start) = transaction.undo_start {
                self.data.truncate(start)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            let restored = self.rollback(&transaction);
            *rows = saved_rows;
            restored.context("restore an uncommitted search record")?;
            return Err(error);
        }
        Ok(())
    }
}

// Parse precisely the reducer's unsigned repeat counter, including a plus
// sign or any number of leading zeros, without retaining its textual suffix.
#[derive(Default)]
struct FailureRepeat {
    prefix: usize,
    suffix: usize,
    value: u64,
    digits: bool,
    plus: bool,
}
impl FailureRepeat {
    fn push(&mut self, byte: u8) -> bool {
        const PREFIX: &[u8] = b" (repeated ";
        const SUFFIX: &[u8] = b" times)";
        if self.prefix < PREFIX.len() {
            if byte != PREFIX[self.prefix] {
                return false;
            }
            self.prefix += 1;
        } else if self.suffix > 0 {
            if self.suffix == SUFFIX.len() || byte != SUFFIX[self.suffix] {
                return false;
            }
            self.suffix += 1;
        } else if byte.is_ascii_digit() {
            let Some(value) = self
                .value
                .checked_mul(10)
                .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            else {
                return false;
            };
            self.value = value;
            self.digits = true;
        } else if byte == b'+' && !self.digits && !self.plus {
            self.plus = true;
        } else if byte == b' ' && self.digits {
            self.suffix = 1;
        } else {
            return false;
        }
        true
    }
    fn finish(self) -> Option<u64> {
        (self.digits && self.suffix == b" times)".len()).then_some(self.value)
    }
}

struct Projection<'a> {
    disk: &'a Disk,
    chat: &'a str,
    rows: &'a mut Rows,
    text: Blob,
    error: RefCell<Option<anyhow::Error>>,
    current: RefCell<&'a mut dyn FnMut() -> bool>,
}

impl Projection<'_> {
    fn check(&self) -> Result<()> {
        ensure!((self.current.borrow_mut())(), "search was released");
        Ok(())
    }
}

impl TranscriptProjection for Projection<'_> {
    fn position(&self, item: &str, speaker: Speaker) -> Option<usize> {
        match self.disk.position(
            &Disk::key(self.chat, item, speaker),
            &mut **self.current.borrow_mut(),
        ) {
            Ok(at) => at.map(|at| at as usize),
            Err(error) => {
                *self.error.borrow_mut() = Some(error);
                None
            }
        }
    }

    fn push(
        &mut self,
        speaker: Speaker,
        item: Option<&str>,
        _: &str,
        model: Option<AgentModel>,
        at: Option<u64>,
    ) -> Result<()> {
        self.check()?;
        let extent = self.disk.extent(self.text)?;
        let row = Row {
            voice: voice(speaker),
            model,
            at,
            head: extent,
            tail: extent,
            len: self.text.len,
            next: 0,
        };
        let position = self.disk.rows.len();
        self.disk.write_row(position, &row)?;
        if self.rows.last != 0 {
            let mut last = self.disk.row(self.rows.last)?;
            last.next = position;
            self.disk.write_row(self.rows.last, &last)?;
        } else {
            self.rows.first = position;
        }
        self.rows.last = position;
        self.rows.count += 1;
        if let Some(item) = item {
            self.disk
                .insert(&Disk::key(self.chat, item, speaker), position)?;
        }
        Ok(())
    }

    fn append(&mut self, index: usize, _: &str) -> Result<bool> {
        self.check()?;
        let mut row = self.disk.row(index as u64)?;
        let extent = self.disk.extent(self.text)?;
        self.disk
            .write_metadata(1, &extent.to_le_bytes(), row.tail)?;
        row.tail = extent;
        row.len = row
            .len
            .checked_add(self.text.len)
            .context("search message length overflow")?;
        self.disk.write_row(index as u64, &row)?;
        Ok(self.text.len != 0)
    }

    fn replace(&mut self, index: usize, _: &str) -> Result<bool> {
        self.check()?;
        let mut row = self.disk.row(index as u64)?;
        let extent = self.disk.extent(self.text)?;
        row.head = extent;
        row.tail = extent;
        row.len = self.text.len;
        self.disk.write_row(index as u64, &row)?;
        Ok(true)
    }

    fn coalesce_failure(&mut self, _: &str) -> Result<bool> {
        if self.rows.last == 0 {
            return Ok(false);
        }
        let row = self.disk.row(self.rows.last)?;
        if row.speaker() != Speaker::Failure || row.len < self.text.len {
            return Ok(false);
        }
        let mut offset = 0_u64;
        let mut equal = true;
        let mut suffix = FailureRepeat::default();
        self.disk.visit_while(&row, |part| {
            self.check()?;
            let count = self.text.len.saturating_sub(offset).min(part.len() as u64) as usize;
            let mut incoming = [0; 64 * 1024];
            if count > 0 {
                self.disk
                    .data
                    .read_exact_at(&mut incoming[..count], self.text.start + offset)?;
            }
            equal &= incoming[..count] == part[..count];
            if !equal {
                return Ok(false);
            }
            for byte in &part[count..] {
                if !suffix.push(*byte) {
                    equal = false;
                    return Ok(false);
                }
            }
            offset += part.len() as u64;
            Ok(true)
        })?;
        if !equal {
            return Ok(false);
        }
        let repeats = if row.len == self.text.len {
            Some(1_u64)
        } else {
            suffix.finish()
        };
        let Some(repeats) = repeats else {
            return Ok(false);
        };
        self.check()?;
        let base = self.disk.extent(self.text)?;
        let suffix = self
            .disk
            .store(format!(" (repeated {} times)", repeats.saturating_add(1)).as_bytes())?;
        let tail = self.disk.extent(suffix)?;
        self.disk.write_metadata(1, &tail.to_le_bytes(), base)?;
        let mut row = row;
        row.head = base;
        row.tail = tail;
        row.len = self.text.len + suffix.len;
        self.disk.write_row(self.rows.last, &row)?;
        Ok(true)
    }

    fn stamp_models(&mut self, model: AgentModel) {
        let result = (|| -> Result<()> {
            let mut at = self.rows.first;
            while at != 0 {
                self.check()?;
                let mut row = self.disk.row(at)?;
                if row.speaker() == Speaker::Agent && row.model.is_none() {
                    row.model = Some(model);
                    self.disk.write_row(at, &row)?;
                }
                at = row.next;
            }
            Ok(())
        })();
        if let Err(error) = result {
            *self.error.borrow_mut() = Some(error);
        }
    }
}
