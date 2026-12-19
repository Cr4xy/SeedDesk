//! Operation-private indexed storage. All codec arrays and pixels share one
//! anonymous disk file and one bounded write-back cache; none is memory-mapped.
use super::Unreadable;
use rustix::fs::{self, FileType, Mode, OFlags};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{DirBuilder, File};
use std::marker::PhantomData;
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::Path;
use std::rc::Rc;

const BLOCK_BYTES: usize = 64 * 1024;
const CACHE_BLOCKS: usize = 256;
const DIRECTORY: &str = "seeddesk-picture-scratch";

fn storage(error: impl std::fmt::Display) -> Unreadable {
    Unreadable::Storage(error.to_string())
}
fn bounds() -> Unreadable {
    Unreadable::Damaged("a decoded picture index is outside its storage".to_owned())
}

/// Shared custody of a single picture operation's temporary file and cache.
#[derive(Clone)]
pub struct Scratch(Rc<RefCell<Store>>);

impl Scratch {
    /// Refuses RAM-backed filesystems so scratch spill does not silently consume memory.
    pub fn new() -> Result<Self, Unreadable> {
        let cache = crate::homes::Home::Cache
            .of_session()
            .ok_or_else(|| storage("the account has no cache directory"))?;
        Self::at_cache(&cache)
    }

    fn at_cache(cache: &Path) -> Result<Self, Unreadable> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(cache)
            .map_err(storage)?;
        let base = fs::open(
            cache,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(storage)?;
        match fs::mkdirat(&base, DIRECTORY, Mode::RWXU) {
            Ok(()) => (),
            Err(error) if error == rustix::io::Errno::EXIST => (),
            Err(error) => return Err(storage(error)),
        }
        let directory = fs::openat(
            &base,
            DIRECTORY,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(storage)?;
        let stat = fs::fstat(&directory).map_err(storage)?;
        require_private_directory(stat.st_uid, stat.st_mode)?;
        require_disk(fs::fstatfs(&directory).map_err(storage)?.f_type as u64)?;
        let file: File = fs::openat(
            &directory,
            ".",
            OFlags::RDWR | OFlags::TMPFILE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(storage)?
        .into();
        // The creation mode may be reduced by umask; tighten/restore only this
        // unnamed inode, never an existing account directory.
        fs::fchmod(&file, Mode::RUSR | Mode::WUSR).map_err(storage)?;
        let stat = fs::fstat(&file).map_err(storage)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_uid != rustix::process::geteuid().as_raw()
            || stat.st_mode & 0o7777 != 0o600
            || stat.st_nlink != 0
        {
            return Err(storage("the scratch file is not private and anonymous"));
        }
        require_disk(fs::fstatfs(&file).map_err(storage)?.f_type as u64)?;
        Self::from_backing(Backing::File(file), CACHE_BLOCKS)
    }

    fn from_backing(backing: Backing, capacity: usize) -> Result<Self, Unreadable> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| Unreadable::OutOfMemory)?;
        let mut index = HashMap::new();
        index
            .try_reserve(capacity)
            .map_err(|_| Unreadable::OutOfMemory)?;
        Ok(Self(Rc::new(RefCell::new(Store {
            backing,
            length: 0,
            capacity,
            clock: 0,
            slots,
            index,
        }))))
    }

    pub fn array<T: Stored>(&self, len: usize, fill: T) -> Result<Array<T>, Unreadable> {
        let bytes = len.checked_mul(T::BYTES).ok_or(Unreadable::OutOfMemory)?;
        let mut store = self.0.borrow_mut();
        let offset = store.length;
        let length = offset
            .checked_add(bytes as u64)
            .filter(|length| *length <= i64::MAX as u64)
            .ok_or(Unreadable::OutOfMemory)?;
        store.backing.resize(length)?;
        store.length = length;
        drop(store);
        let array = Array {
            scratch: self.clone(),
            offset,
            len,
            element: PhantomData,
        };
        let mut encoded = [0; 256];
        fill.encode(&mut encoded[..T::BYTES]);
        // Extending a regular file supplies zeros without another full write.
        if encoded[..T::BYTES].iter().any(|byte| *byte != 0) {
            array.fill(fill)?;
        }
        Ok(array)
    }

    /// Flushes dirty cache slots to the backing file without fsync (ephemeral scratch).
    pub fn flush(&self) -> Result<(), Unreadable> {
        let mut store = self.0.borrow_mut();
        for slot in 0..store.slots.len() {
            store.flush_slot(slot)?;
        }
        Ok(())
    }

    /// Uses memory backing so tests work under a tmpfs-backed HOME.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::from_backing(
            Backing::Memory {
                bytes: Vec::new(),
                fail_read: false,
                fail_write: false,
            },
            2,
        )
        .expect("small test cache")
    }
}

fn require_private_directory(owner: u32, mode: u32) -> Result<(), Unreadable> {
    if FileType::from_raw_mode(mode) != FileType::Directory
        || owner != rustix::process::geteuid().as_raw()
        || mode & 0o7777 != 0o700
    {
        return Err(storage(
            "the scratch directory must be owned by this account with permissions 0700",
        ));
    }
    Ok(())
}

fn require_disk(kind: u64) -> Result<(), Unreadable> {
    // Linux filesystem magic values. Masking handles FsWord's signed 32-bit
    // representation on architectures where RAMFS_MAGIC has its high bit set.
    if matches!(
        kind & 0xffff_ffff, // theme-ratchet: content
        0x0102_1994 | 0x8584_58f6
    ) {
        return Err(storage(
            "the cache is on tmpfs or ramfs; picture scratch needs disk storage",
        ));
    }
    // A layered filesystem can have a RAM upper layer, so its magic cannot
    // establish disk backing. Admit the known local disk filesystems only.
    if !matches!(
        kind & 0xffff_ffff, // theme-ratchet: content
        0xef53 | 0x5846_5342 | 0x9123_683e | 0xf2f5_2010 | 0x2fc1_2fc1 | 0xca45_1a4e
    ) {
        return Err(storage(
            "the cache filesystem cannot be verified as disk storage",
        ));
    }
    Ok(())
}

enum Backing {
    File(File),
    #[cfg(test)]
    Memory {
        bytes: Vec<u8>,
        fail_read: bool,
        fail_write: bool,
    },
}
impl Backing {
    fn resize(&mut self, length: u64) -> Result<(), Unreadable> {
        match self {
            Self::File(file) => file.set_len(length).map_err(storage),
            #[cfg(test)]
            Self::Memory { bytes, .. } => {
                let length = usize::try_from(length).map_err(|_| Unreadable::OutOfMemory)?;
                // Test-only 8 MiB cap; production disk backing has no content-size ceiling.
                if length > 8 * 1024 * 1024 {
                    return Err(Unreadable::OutOfMemory);
                }
                bytes
                    .try_reserve(length.saturating_sub(bytes.len()))
                    .map_err(|_| Unreadable::OutOfMemory)?;
                bytes.resize(length, 0);
                Ok(())
            }
        }
    }
    fn read(&self, offset: u64, output: &mut [u8]) -> Result<(), Unreadable> {
        match self {
            Self::File(file) => file.read_exact_at(output, offset).map_err(storage),
            #[cfg(test)]
            Self::Memory {
                bytes, fail_read, ..
            } => {
                if *fail_read {
                    return Err(storage("injected scratch read failure"));
                }
                let start = offset as usize;
                output.copy_from_slice(bytes.get(start..start + output.len()).ok_or_else(bounds)?);
                Ok(())
            }
        }
    }
    fn write(&mut self, offset: u64, input: &[u8]) -> Result<(), Unreadable> {
        match self {
            Self::File(file) => file.write_all_at(input, offset).map_err(storage),
            #[cfg(test)]
            Self::Memory {
                bytes, fail_write, ..
            } => {
                if *fail_write {
                    return Err(storage("injected scratch write failure"));
                }
                let start = offset as usize;
                bytes
                    .get_mut(start..start + input.len())
                    .ok_or_else(bounds)?
                    .copy_from_slice(input);
                Ok(())
            }
        }
    }
}

struct Block {
    number: u64,
    bytes: Vec<u8>,
    dirty: bool,
    used: u64,
}
struct Store {
    backing: Backing,
    length: u64,
    capacity: usize,
    clock: u64,
    slots: Vec<Block>,
    index: HashMap<u64, usize>,
}
impl Store {
    fn flush_slot(&mut self, slot: usize) -> Result<(), Unreadable> {
        let block = &mut self.slots[slot];
        if block.dirty {
            let offset = block.number * BLOCK_BYTES as u64;
            let count = (self.length - offset).min(BLOCK_BYTES as u64) as usize;
            self.backing.write(offset, &block.bytes[..count])?;
            block.dirty = false;
        }
        Ok(())
    }
    fn block(&mut self, number: u64) -> Result<usize, Unreadable> {
        if self.clock == u64::MAX {
            // Preserve relative recency without an eventually wrapping clock.
            self.slots.sort_unstable_by_key(|block| block.used);
            self.index.clear();
            for (slot, block) in self.slots.iter_mut().enumerate() {
                block.used = slot as u64;
                self.index
                    .try_reserve(1)
                    .map_err(|_| Unreadable::OutOfMemory)?;
                self.index.insert(block.number, slot);
            }
            self.clock = self.slots.len() as u64;
        }
        self.clock += 1;
        if let Some(&slot) = self.index.get(&number) {
            self.slots[slot].used = self.clock;
            return Ok(slot);
        }
        let slot = if self.slots.len() < self.capacity {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(BLOCK_BYTES)
                .map_err(|_| Unreadable::OutOfMemory)?;
            bytes.resize(BLOCK_BYTES, 0);
            self.slots.push(Block {
                number,
                bytes,
                dirty: false,
                used: self.clock,
            });
            self.slots.len() - 1
        } else {
            let slot = self
                .slots
                .iter()
                .enumerate()
                .min_by_key(|(_, block)| block.used)
                .map(|(slot, _)| slot)
                .expect("nonempty cache");
            self.flush_slot(slot)?;
            self.index.remove(&self.slots[slot].number);
            slot
        };
        let block = &mut self.slots[slot];
        block.number = number;
        block.dirty = false;
        block.used = self.clock;
        block.bytes.fill(0);
        let offset = number * BLOCK_BYTES as u64;
        let count = (self.length - offset).min(BLOCK_BYTES as u64) as usize;
        if let Err(error) = self.backing.read(offset, &mut block.bytes[..count]) {
            // A failed read must not become a zero/partial cache hit later.
            self.slots.swap_remove(slot);
            if let Some(moved) = self.slots.get(slot) {
                if let Some(index) = self.index.get_mut(&moved.number) {
                    *index = slot;
                }
            }
            return Err(error);
        }
        self.index
            .try_reserve(1)
            .map_err(|_| Unreadable::OutOfMemory)?;
        self.index.insert(number, slot);
        Ok(slot)
    }
    fn read(&mut self, mut offset: u64, mut output: &mut [u8]) -> Result<(), Unreadable> {
        while !output.is_empty() {
            let slot = self.block(offset / BLOCK_BYTES as u64)?;
            let within = (offset % BLOCK_BYTES as u64) as usize;
            let count = output.len().min(BLOCK_BYTES - within);
            output[..count].copy_from_slice(&self.slots[slot].bytes[within..within + count]);
            offset += count as u64;
            output = &mut output[count..];
        }
        Ok(())
    }
    fn write(&mut self, mut offset: u64, mut input: &[u8]) -> Result<(), Unreadable> {
        while !input.is_empty() {
            let slot = self.block(offset / BLOCK_BYTES as u64)?;
            let within = (offset % BLOCK_BYTES as u64) as usize;
            let count = input.len().min(BLOCK_BYTES - within);
            let block = &mut self.slots[slot];
            block.bytes[within..within + count].copy_from_slice(&input[..count]);
            block.dirty = true;
            offset += count as u64;
            input = &input[count..];
        }
        Ok(())
    }
}

mod sealed {
    pub trait Sealed {}
}
pub trait Stored: sealed::Sealed + Copy {
    const BYTES: usize;
    fn encode(self, output: &mut [u8]);
    fn decode(input: &[u8]) -> Self;
}
macro_rules! stored {
    ($($ty:ty),+) => {$ (
        impl sealed::Sealed for $ty {}
        impl Stored for $ty {
            const BYTES: usize = std::mem::size_of::<Self>();
            fn encode(self, output: &mut [u8]) { output.copy_from_slice(&self.to_le_bytes()); }
            fn decode(input: &[u8]) -> Self { Self::from_le_bytes(input.try_into().expect("stored value width")) }
        }
    )+ };
}
stored!(u8, u16, u32, i16, i32, f32);
impl sealed::Sealed for [i32; 64] {}
impl Stored for [i32; 64] {
    const BYTES: usize = 256;
    fn encode(self, output: &mut [u8]) {
        for (value, bytes) in self.into_iter().zip(output.as_chunks_mut::<4>().0) {
            value.encode(bytes);
        }
    }
    fn decode(input: &[u8]) -> Self {
        let mut values = [0; 64];
        for (value, bytes) in values.iter_mut().zip(input.as_chunks::<4>().0) {
            *value = i32::decode(bytes);
        }
        values
    }
}

#[derive(Clone)]
pub struct Array<T: Stored> {
    scratch: Scratch,
    offset: u64,
    len: usize,
    element: PhantomData<T>,
}
impl<T: Stored> Array<T> {
    pub fn len(&self) -> usize {
        self.len
    }
    fn offset(&self, start: usize, count: usize) -> Result<u64, Unreadable> {
        if start.checked_add(count).is_none_or(|end| end > self.len) {
            return Err(bounds());
        }
        Ok(self.offset + (start * T::BYTES) as u64)
    }
    pub fn get(&self, index: usize) -> Result<T, Unreadable> {
        let mut bytes = [0; 256];
        self.scratch
            .0
            .borrow_mut()
            .read(self.offset(index, 1)?, &mut bytes[..T::BYTES])?;
        Ok(T::decode(&bytes[..T::BYTES]))
    }
    pub fn set(&self, index: usize, value: T) -> Result<(), Unreadable> {
        let mut bytes = [0; 256];
        value.encode(&mut bytes[..T::BYTES]);
        self.scratch
            .0
            .borrow_mut()
            .write(self.offset(index, 1)?, &bytes[..T::BYTES])
    }
    pub fn read(&self, start: usize, output: &mut [T]) -> Result<(), Unreadable> {
        let mut offset = self.offset(start, output.len())?;
        let mut bytes = [0; BLOCK_BYTES];
        let mut store = self.scratch.0.borrow_mut();
        for chunk in output.chunks_mut(BLOCK_BYTES / T::BYTES) {
            let count = chunk.len() * T::BYTES;
            store.read(offset, &mut bytes[..count])?;
            for (value, encoded) in chunk.iter_mut().zip(bytes[..count].chunks_exact(T::BYTES)) {
                *value = T::decode(encoded);
            }
            offset += count as u64;
        }
        Ok(())
    }
    pub fn write(&self, start: usize, input: &[T]) -> Result<(), Unreadable> {
        let mut offset = self.offset(start, input.len())?;
        let mut bytes = [0; BLOCK_BYTES];
        let mut store = self.scratch.0.borrow_mut();
        for chunk in input.chunks(BLOCK_BYTES / T::BYTES) {
            let count = chunk.len() * T::BYTES;
            for (value, encoded) in chunk.iter().zip(bytes[..count].chunks_exact_mut(T::BYTES)) {
                value.encode(encoded);
            }
            store.write(offset, &bytes[..count])?;
            offset += count as u64;
        }
        Ok(())
    }
    pub fn fill(&self, value: T) -> Result<(), Unreadable> {
        let mut bytes = [0; BLOCK_BYTES];
        for encoded in bytes.chunks_exact_mut(T::BYTES) {
            value.encode(encoded);
        }
        let mut store = self.scratch.0.borrow_mut();
        let mut offset = self.offset;
        let end = self.offset + (self.len * T::BYTES) as u64;
        while offset < end {
            let count = (end - offset).min(BLOCK_BYTES as u64) as usize;
            store.write(offset, &bytes[..count])?;
            offset += count as u64;
        }
        Ok(())
    }
}

/// Straight-alpha ARGB pixels with exact running statistics. Overwrites (GIF
/// disposal, ICO masks, and interlaced decoding) replace their contribution.
pub struct Raster {
    width: u32,
    height: u32,
    pixels: Array<u32>,
    alpha: Cell<u128>,
    luma: Cell<u128>,
}
fn contribution(pixel: u32) -> (u128, u128) {
    let alpha = u128::from(pixel >> 24);
    let luma = (54 * ((pixel >> 16) & 255) + 183 * ((pixel >> 8) & 255) + 19 * (pixel & 255)) >> 8;
    (alpha, alpha * u128::from(luma))
}
impl Raster {
    pub fn new(width: u32, height: u32, fill: u32, scratch: &Scratch) -> Result<Self, Unreadable> {
        super::check(
            width,
            height,
            super::Limits {
                max_edge: u32::MAX,
                max_pixels: u64::MAX,
            },
        )?;
        let len = usize::try_from(u64::from(width) * u64::from(height))
            .map_err(|_| Unreadable::OutOfMemory)?;
        let pixels = scratch.array(len, fill)?;
        let (alpha, luma) = contribution(fill);
        Ok(Self {
            width,
            height,
            pixels,
            alpha: Cell::new(alpha * len as u128),
            luma: Cell::new(luma * len as u128),
        })
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn alpha_luma(&self) -> (u128, u128) {
        (self.alpha.get(), self.luma.get())
    }
    fn index(&self, y: u32, x: u32, count: usize) -> Result<usize, Unreadable> {
        if y >= self.height || x > self.width || count > (self.width - x) as usize {
            return Err(bounds());
        }
        Ok(y as usize * self.width as usize + x as usize)
    }
    pub fn pixel(&self, x: u32, y: u32) -> Result<u32, Unreadable> {
        self.pixels.get(self.index(y, x, 1)?)
    }
    pub fn set_pixel(&self, x: u32, y: u32, pixel: u32) -> Result<(), Unreadable> {
        let index = self.index(y, x, 1)?;
        let before = contribution(self.pixels.get(index)?);
        self.pixels.set(index, pixel)?;
        self.replace(before, contribution(pixel));
        Ok(())
    }
    fn replace(&self, before: (u128, u128), after: (u128, u128)) {
        self.alpha.set(self.alpha.get() - before.0 + after.0);
        self.luma.set(self.luma.get() - before.1 + after.1);
    }
    pub fn read_span(&self, y: u32, x: u32, output: &mut [u32]) -> Result<(), Unreadable> {
        self.pixels.read(self.index(y, x, output.len())?, output)
    }
    pub fn write_span(&self, y: u32, x: u32, input: &[u32]) -> Result<(), Unreadable> {
        let mut index = self.index(y, x, input.len())?;
        let mut before = [0; 1024];
        for chunk in input.chunks(before.len()) {
            self.pixels.read(index, &mut before[..chunk.len()])?;
            self.pixels.write(index, chunk)?;
            for (&old, &new) in before.iter().zip(chunk) {
                self.replace(contribution(old), contribution(new));
            }
            index += chunk.len();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_ranges_share_a_bounded_cache_and_survive_dirty_evictions() {
        let scratch = Scratch::for_test();
        let bytes = scratch.array(BLOCK_BYTES * 3 + 7, 0_u8).unwrap();
        let words = scratch.array(BLOCK_BYTES / 4 + 3, 0x1234_5678_u32).unwrap();
        for index in 0..bytes.len() {
            bytes.set(index, (index % 251) as u8).unwrap();
        }
        scratch.flush().unwrap();
        for index in [
            0,
            BLOCK_BYTES - 1,
            BLOCK_BYTES,
            BLOCK_BYTES * 2,
            bytes.len() - 1,
        ] {
            assert_eq!(bytes.get(index).unwrap(), (index % 251) as u8);
        }
        let mut span = [0; 99];
        bytes.read(BLOCK_BYTES - 4, &mut span).unwrap();
        for (at, &byte) in span.iter().enumerate() {
            assert_eq!(byte, ((BLOCK_BYTES - 4 + at) % 251) as u8);
        }
        assert_eq!(words.get(0).unwrap(), 0x1234_5678);
        assert_eq!(words.get(words.len() - 1).unwrap(), 0x1234_5678);
        words.fill(0).unwrap();
        let mut zeros = [7; 13];
        words.read(1, &mut zeros).unwrap();
        assert_eq!(zeros, [0; 13]);
        assert!(bytes.get(bytes.len()).is_err());
        assert!(bytes.write(usize::MAX, &[1]).is_err());
        assert!(scratch.array(usize::MAX, 0_u32).is_err());
        bytes.read(bytes.len(), &mut []).unwrap();
        let store = scratch.0.borrow();
        assert_eq!(store.slots.len(), 2);
        assert_eq!(
            store
                .slots
                .iter()
                .map(|block| block.bytes.len())
                .sum::<usize>(),
            2 * BLOCK_BYTES
        );
        assert_eq!(CACHE_BLOCKS * BLOCK_BYTES, 16 * 1024 * 1024);
    }

    #[test]
    fn typed_values_preserve_signed_float_and_coefficient_bits() {
        let scratch = Scratch::for_test();
        let shorts = scratch.array(3, -123_i16).unwrap();
        shorts.write(1, &[i16::MIN, i16::MAX]).unwrap();
        let mut short_values = [0; 3];
        shorts.read(0, &mut short_values).unwrap();
        assert_eq!(short_values, [-123, i16::MIN, i16::MAX]);
        assert_eq!(
            scratch.array(1, 0xabcd_u16).unwrap().get(0).unwrap(),
            0xabcd
        );
        let coefficients = scratch.array(2, [i32::MIN; 64]).unwrap();
        let mut block = [0; 64];
        block[31] = i32::MAX;
        coefficients.set(1, block).unwrap();
        assert_eq!(coefficients.get(0).unwrap(), [i32::MIN; 64]);
        assert_eq!(coefficients.get(1).unwrap(), block);
        let floats = scratch.array(3, -0.0_f32).unwrap();
        floats
            .write(1, &[f32::from_bits(0x7fc0_1234), f32::INFINITY])
            .unwrap();
        assert_eq!(floats.get(0).unwrap().to_bits(), (-0.0_f32).to_bits());
        assert_eq!(floats.get(1).unwrap().to_bits(), 0x7fc0_1234);
        assert_eq!(floats.get(2).unwrap(), f32::INFINITY);
    }

    #[test]
    fn zero_extensions_are_sparse_and_storage_failures_are_not_zero_pixels() {
        let scratch = Scratch::for_test();
        let array = scratch.array(BLOCK_BYTES * 3, 0_u8).unwrap();
        assert!(scratch.0.borrow().slots.is_empty());
        if let Backing::Memory { fail_read, .. } = &mut scratch.0.borrow_mut().backing {
            *fail_read = true;
        }
        assert!(matches!(array.get(0), Err(Unreadable::Storage(_))));
        if let Backing::Memory { fail_read, .. } = &mut scratch.0.borrow_mut().backing {
            *fail_read = false;
        }
        array.set(0, 97).unwrap();
        if let Backing::Memory { fail_write, .. } = &mut scratch.0.borrow_mut().backing {
            *fail_write = true;
        }
        assert!(matches!(scratch.flush(), Err(Unreadable::Storage(_))));
        assert_eq!(array.get(BLOCK_BYTES).unwrap(), 0);
        assert!(matches!(
            array.get(BLOCK_BYTES * 2),
            Err(Unreadable::Storage(_))
        ));
        if let Backing::Memory { fail_write, .. } = &mut scratch.0.borrow_mut().backing {
            *fail_write = false;
        }
        scratch.flush().unwrap();
        assert_eq!(array.get(0).unwrap(), 97);
        assert_eq!(array.get(BLOCK_BYTES * 2).unwrap(), 0);
    }

    #[test]
    fn scratch_requires_private_account_directory_and_known_disk_backing() {
        let account = rustix::process::geteuid().as_raw();
        assert!(require_private_directory(account, 0o040700).is_ok());
        for mode in [0o040755, 0o040770, 0o041700, 0o100700] {
            assert!(matches!(
                require_private_directory(account, mode),
                Err(Unreadable::Storage(_))
            ));
        }
        assert!(require_private_directory(account.wrapping_add(1), 0o040700).is_err());
        for kind in [0x0102_1994, 0x8584_58f6, 0x794c_7630, 0] {
            assert!(require_disk(kind).is_err());
        }
        for kind in [
            0xef53,
            0x5846_5342,
            0x9123_683e,
            0xf2f5_2010,
            0x2fc1_2fc1,
            0xca45_1a4e,
        ] {
            assert!(require_disk(kind).is_ok());
        }
    }

    #[test]
    fn raster_statistics_replace_old_pixels_without_an_extra_scan() {
        let scratch = Scratch::for_test();
        let raster = Raster::new(3, 2, 0xff10_2030, &scratch).unwrap();
        assert_eq!(raster.alpha_luma(), (1530, 44370));
        let mut expected = [0xff10_2030; 6];
        raster.set_pixel(1, 1, 0x0000_ffff).unwrap();
        expected[4] = 0x0000_ffff;
        raster
            .write_span(0, 1, &[0x80ff_0000, 0xff00_ff00])
            .unwrap();
        expected[1..3].copy_from_slice(&[0x80ff_0000, 0xff00_ff00]);
        raster.write_span(0, 1, &[0x01ff_ffff]).unwrap();
        expected[1] = 0x01ff_ffff;
        // Three original pixels (luma 29), transparent cyan, one nearly
        // transparent white pixel (255), and opaque green (182).
        let expected_sums = (1021, 68850);
        assert_eq!(raster.alpha_luma(), expected_sums);
        let mut row = [0; 3];
        raster.read_span(1, 0, &mut row).unwrap();
        assert_eq!(row, expected[3..]);
        assert!(raster.set_pixel(3, 0, 0).is_err());
        assert!(raster.read_span(2, 0, &mut []).is_err());
        assert_eq!(raster.alpha_luma(), expected_sums);
    }
}
