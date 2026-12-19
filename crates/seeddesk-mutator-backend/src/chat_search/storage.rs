//! Memory-first random-access storage under one panel-wide allowance. Growing
//! arenas spill to private unlinked files; ordinary small searches do no writes.

use anyhow::{ensure, Result};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    rc::Rc,
};

#[cfg(test)]
use std::os::unix::fs::MetadataExt;

const BLOCK: usize = 64 * 1024;
// Conservatively include the map node and its allocation alongside each slab.
const COST: usize = BLOCK + 256;

#[cfg(test)]
thread_local! { static WRITTEN_BYTES: Cell<u64> = const { Cell::new(0) }; }
#[cfg(test)]
pub(super) fn written_bytes_for_test() -> u64 {
    WRITTEN_BYTES.get()
}

pub(super) struct Budget {
    pub limit: Cell<usize>,
    pub used: Cell<usize>,
}

impl Budget {
    pub fn new(limit: usize) -> Rc<Self> {
        Rc::new(Self {
            limit: Cell::new(limit),
            used: Cell::new(0),
        })
    }
}

enum Backing {
    Memory(BTreeMap<u64, Box<[u8]>>),
    File(File),
}

pub(super) struct Storage {
    backing: RefCell<Backing>,
    budget: Rc<Budget>,
    directory: PathBuf,
    length: Cell<u64>,
    cursor: Cell<u64>,
    #[cfg(test)]
    read: Cell<u64>,
    #[cfg(test)]
    written: Cell<u64>,
}

impl Storage {
    pub fn new(directory: &Path, budget: Rc<Budget>) -> Self {
        Self {
            backing: RefCell::new(Backing::Memory(BTreeMap::new())),
            budget,
            directory: directory.to_owned(),
            length: Cell::new(0),
            cursor: Cell::new(0),
            #[cfg(test)]
            read: Cell::new(0),
            #[cfg(test)]
            written: Cell::new(0),
        }
    }

    pub fn len(&self) -> u64 {
        self.length.get()
    }
    pub fn set_len(&self, length: u64) -> Result<()> {
        ensure!(length >= self.len(), "search arenas only grow");
        if let Backing::File(file) = &*self.backing.borrow() {
            file.set_len(length)?;
        }
        self.length.set(length);
        Ok(())
    }

    /// Discard an uncommitted suffix, returning its slabs to the shared
    /// allowance. Clearing a retained partial slab preserves sparse-file
    /// semantics if a later operation grows the arena through that interval.
    pub fn truncate(&self, length: u64) -> Result<()> {
        ensure!(length <= self.len(), "search rollback cannot grow an arena");
        match &mut *self.backing.borrow_mut() {
            Backing::File(file) => file.set_len(length)?,
            Backing::Memory(blocks) => {
                let discarded = blocks.split_off(&length.div_ceil(BLOCK as u64));
                self.budget
                    .used
                    .set(self.budget.used.get() - discarded.len() * COST);
                if !length.is_multiple_of(BLOCK as u64) {
                    if let Some(last) = blocks.get_mut(&(length / BLOCK as u64)) {
                        let end = self
                            .len()
                            .saturating_sub(length / BLOCK as u64 * BLOCK as u64)
                            .min(BLOCK as u64) as usize;
                        last[length as usize % BLOCK..end].fill(0);
                    }
                }
            }
        }
        self.length.set(length);
        self.cursor.set(self.cursor.get().min(length));
        Ok(())
    }

    pub fn spill(&self) -> Result<()> {
        let mut backing = self.backing.borrow_mut();
        if let Backing::Memory(blocks) = &*backing {
            // Keep spill on the transcript filesystem, rather than choosing
            // a temporary directory that might itself consume desktop RAM.
            let file = tempfile::tempfile_in(&self.directory)?;
            for (index, bytes) in blocks {
                let at = index * BLOCK as u64;
                let count = self.len().saturating_sub(at).min(BLOCK as u64) as usize;
                file.write_all_at(&bytes[..count], at)?;
                #[cfg(test)]
                self.written.set(self.written.get() + count as u64);
            }
            file.set_len(self.len())?;
            self.budget
                .used
                .set(self.budget.used.get() - blocks.len() * COST);
            *backing = Backing::File(file);
        }
        Ok(())
    }

    pub fn read_exact_at(&self, target: &mut [u8], at: u64) -> Result<()> {
        ensure!(
            at.checked_add(target.len() as u64)
                .is_some_and(|end| end <= self.len()),
            "search cache became shorter"
        );
        match &*self.backing.borrow() {
            Backing::File(file) => {
                file.read_exact_at(target, at)?;
                #[cfg(test)]
                self.read.set(self.read.get() + target.len() as u64);
            }
            Backing::Memory(blocks) => {
                let mut at = at;
                let mut target = target;
                while !target.is_empty() {
                    let index = at / BLOCK as u64;
                    let begin = at as usize % BLOCK;
                    let count = target.len().min(BLOCK - begin);
                    if let Some(bytes) = blocks.get(&index) {
                        target[..count].copy_from_slice(&bytes[begin..begin + count]);
                    } else {
                        target[..count].fill(0);
                    }
                    at += count as u64;
                    target = &mut target[count..];
                }
            }
        }
        Ok(())
    }

    pub fn write_all_at(&self, mut bytes: &[u8], mut at: u64) -> Result<()> {
        while !bytes.is_empty() {
            let mut backing = self.backing.borrow_mut();
            match &mut *backing {
                Backing::File(file) => {
                    file.write_all_at(bytes, at)?;
                    #[cfg(test)]
                    WRITTEN_BYTES.set(WRITTEN_BYTES.get() + bytes.len() as u64);
                    #[cfg(test)]
                    self.written.set(self.written.get() + bytes.len() as u64);
                    self.length.set(self.len().max(at + bytes.len() as u64));
                    return Ok(());
                }
                Backing::Memory(blocks) => {
                    let index = at / BLOCK as u64;
                    if let std::collections::btree_map::Entry::Vacant(entry) = blocks.entry(index) {
                        if self.budget.used.get().saturating_add(COST) > self.budget.limit.get() {
                            drop(backing);
                            self.spill()?;
                            continue;
                        }
                        let mut block = Vec::new();
                        block.try_reserve_exact(BLOCK)?;
                        block.resize(BLOCK, 0);
                        entry.insert(block.into_boxed_slice());
                        self.budget.used.set(self.budget.used.get() + COST);
                    }
                    let begin = at as usize % BLOCK;
                    let count = bytes.len().min(BLOCK - begin);
                    blocks.get_mut(&index).unwrap()[begin..begin + count]
                        .copy_from_slice(&bytes[..count]);
                    #[cfg(test)]
                    WRITTEN_BYTES.set(WRITTEN_BYTES.get() + count as u64);
                    bytes = &bytes[count..];
                    at += count as u64;
                    self.length.set(self.len().max(at));
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn identity(&self) -> Option<(u64, u64)> {
        match &*self.backing.borrow() {
            Backing::Memory(_) => None,
            Backing::File(file) => {
                let metadata = file.metadata().unwrap();
                Some((metadata.dev(), metadata.ino()))
            }
        }
    }

    #[cfg(test)]
    pub fn io_bytes(&self) -> (u64, u64) {
        (self.read.get(), self.written.get())
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        if let Backing::Memory(blocks) = self.backing.get_mut() {
            self.budget
                .used
                .set(self.budget.used.get() - blocks.len() * COST);
        }
    }
}

impl Write for &Storage {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all_at(bytes, self.cursor.get())
            .map_err(io::Error::other)?;
        self.cursor.set(self.cursor.get() + bytes.len() as u64);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for &Storage {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let position = match position {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.cursor.get().checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::other("search storage position overflow"))?;
        self.cursor.set(position);
        Ok(position)
    }
}
