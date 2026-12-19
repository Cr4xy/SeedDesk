//! Memory the kernel leaves out of every core dump of this process.
//!
//! A core limit of zero does not stop every collector: the kernel ignores the
//! limit when `core_pattern` pipes cores to a program, and the collector then
//! decides for itself. A page marked `MADV_DONTDUMP` is left out of the core
//! by the kernel itself, whatever collects it. This module is the one place
//! such pages are made: [`map_no_dump_pages`] maps and marks them, and
//! [`wipe_and_unmap`] zeroes what they held and gives them back. A typed
//! password field (`seeddesk_session_policy::secret_text`), a submitted answer
//! ([`crate::desktop_protocol::SessionResponse`]) and every answer the desktop
//! generation encodes for the broker live in them.
//!
//! The pages are not locked into memory: swap remains the host's policy.

use std::{fmt, io, ptr::NonNull};

fn page_size() -> io::Result<usize> {
    // SAFETY: sysconf only reads a system constant.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(size)
        .ok()
        .filter(|size| size.is_power_of_two())
        .ok_or_else(|| io::Error::other("the system reported no usable page size"))
}

fn whole_pages(length: usize) -> io::Result<usize> {
    let page = page_size()?;
    length
        .max(1)
        .checked_next_multiple_of(page)
        .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))
}

/// Marks a mapping `MADV_DONTDUMP`.
///
/// # Safety
///
/// `address..address + length` must be a whole private anonymous mapping this
/// process made and still owns.
unsafe fn mark_no_dump(address: *mut libc::c_void, length: usize) -> io::Result<()> {
    // SAFETY: the caller guarantees the range is a mapping it owns; marking it
    // changes only whether a core dump includes it.
    if unsafe { libc::madvise(address, length, libc::MADV_DONTDUMP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Unmaps and errors if MADV_DONTDUMP fails so callers never hold ordinary dumpable memory.
pub fn map_no_dump_pages(length: usize) -> io::Result<(NonNull<u8>, usize)> {
    let mapped = whole_pages(length)?;
    // SAFETY: a new private anonymous mapping of a nonzero length at an
    // address the kernel chooses; it aliases nothing in this process.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            mapped,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if address == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: exactly the mapping made above, which nothing else refers to.
    if let Err(error) = unsafe { mark_no_dump(address, mapped) } {
        // SAFETY: the mapping made above, which nothing else refers to.
        unsafe { libc::munmap(address, mapped) };
        return Err(error);
    }
    let Some(page) = NonNull::new(address.cast::<u8>()) else {
        // SAFETY: as above; a mapping at address zero is still a mapping.
        unsafe { libc::munmap(address, mapped) };
        return Err(io::Error::other(
            "the kernel mapped the pages at address zero",
        ));
    };
    Ok((page, mapped))
}

/// Zeroes the first `used` bytes of a range [`map_no_dump_pages`] made, then
/// unmaps all `mapped` bytes of it.
///
/// Only the bytes in use are written: the rest are still the kernel's zeroes,
/// and writing them would only fault in pages nothing ever touched.
///
/// # Safety
///
/// `address` and `mapped` must be exactly what [`map_no_dump_pages`] answered
/// (or what a later `mremap` of that range made of it), `used` must not exceed
/// `mapped`, the caller must own the range alone, and no reference into it may
/// outlive this call.
pub unsafe fn wipe_and_unmap(address: NonNull<u8>, mapped: usize, used: usize) {
    // SAFETY: the caller guarantees the first `used` bytes are inside a
    // writable mapping it owns alone and that nothing else borrows them.
    let written = unsafe { std::slice::from_raw_parts_mut(address.as_ptr(), used.min(mapped)) };
    super::zero_bytes(written);
    // SAFETY: the caller guarantees the whole range is its own mapping.
    unsafe { libc::munmap(address.as_ptr().cast(), mapped) };
}

/// Growable MADV_DONTDUMP buffer: grows via mremap (moving pages without leaving old copies in
/// freed memory), re-applies MADV_DONTDUMP, never falls back to ordinary memory, zeroes on Drop,
/// and omits Clone/Debug.
pub struct NoDumpBytes {
    pages: NonNull<u8>,
    mapped: usize,
    len: usize,
}

// SAFETY: the value alone owns its mapping and nothing else holds its address,
// so moving the value to another thread moves sole access with it.
unsafe impl Send for NoDumpBytes {}
// SAFETY: a shared reference only ever reads the written bytes; every write
// takes `&mut self`, so no two threads can write, or write and read, at once.
unsafe impl Sync for NoDumpBytes {}

impl NoDumpBytes {
    pub fn new() -> io::Result<Self> {
        let (pages, mapped) = map_no_dump_pages(1)?;
        Ok(Self {
            pages,
            mapped,
            len: 0,
        })
    }

    fn reserve(&mut self, required: usize) -> io::Result<()> {
        if required <= self.mapped {
            return Ok(());
        }
        let page = page_size()?;
        let grown = required
            .div_ceil(page)
            .checked_next_power_of_two()
            .and_then(|pages| pages.checked_mul(page))
            .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))?;
        // SAFETY: the old range is exactly this value's own mapping, which no
        // borrow can reach while `&mut self` is held; `MREMAP_MAYMOVE` lets the
        // kernel move its pages to a new address without copying them.
        let moved = unsafe {
            libc::mremap(
                self.pages.as_ptr().cast(),
                self.mapped,
                grown,
                libc::MREMAP_MAYMOVE,
            )
        };
        if moved == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        // The old range is gone either way; this value owns the new one now.
        self.pages = NonNull::new(moved.cast::<u8>())
            .ok_or_else(|| io::Error::other("the kernel moved the pages to address zero"))?;
        self.mapped = grown;
        // SAFETY: exactly the mapping `mremap` answered, owned by this value.
        unsafe { mark_no_dump(moved, grown) }
    }
}

impl io::Write for NoDumpBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let end = self
            .len
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))?;
        self.reserve(end)?;
        // SAFETY: `reserve` made the mapping at least `end` bytes long; it is
        // writable and borrowed exclusively through `&mut self`, and `bytes`
        // cannot point into it because no shared borrow of it exists.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.pages.as_ptr().add(self.len),
                bytes.len(),
            );
        }
        self.len = end;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl std::ops::Deref for NoDumpBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the first `len` bytes of the mapping were written by `write`
        // and the mapping lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.pages.as_ptr(), self.len) }
    }
}

impl Drop for NoDumpBytes {
    fn drop(&mut self) {
        // SAFETY: the mapping this value made and owns alone; no borrow of it
        // can outlive `self`, and `len` never exceeds `mapped`.
        unsafe { wipe_and_unmap(self.pages, self.mapped, self.len) };
    }
}

impl fmt::Debug for NoDumpBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

pub fn excluded_from_core_dumps(address: *const u8) -> bool {
    let address = address as usize;
    let Ok(smaps) = std::fs::read_to_string("/proc/self/smaps") else {
        return false;
    };
    let mut inside = false;
    for line in smaps.lines() {
        let first = line.split_whitespace().next().unwrap_or_default();
        if let Some((start, end)) = first.split_once('-') {
            if let (Ok(start), Ok(end)) = (
                usize::from_str_radix(start, 16),
                usize::from_str_radix(end, 16),
            ) {
                inside = (start..end).contains(&address);
                continue;
            }
        }
        if inside {
            if let Some(flags) = line.strip_prefix("VmFlags:") {
                return flags.split_whitespace().any(|flag| flag == "dd");
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn pattern(length: usize, seed: u8) -> Vec<u8> {
        (0..length)
            .map(|index| seed.wrapping_add((index % 251) as u8))
            .collect()
    }

    #[test]
    fn growing_keeps_every_written_byte_in_pages_left_out_of_core_dumps() {
        let page = page_size().unwrap();
        let mut bytes = NoDumpBytes::new().unwrap();
        let mut expected = Vec::new();
        for (length, seed) in [(1, 7), (3 * page, 11), (40 * page, 13)] {
            let chunk = pattern(length, seed);
            bytes.write_all(&chunk).unwrap();
            expected.extend_from_slice(&chunk);
            assert_eq!(&bytes[..], &expected[..]);
            assert!(excluded_from_core_dumps(bytes.as_ptr()));
            assert!(excluded_from_core_dumps(&bytes[bytes.len() - 1]));
        }
        assert_eq!(format!("{bytes:?}"), "[redacted]");
    }

    #[test]
    fn the_page_check_tells_no_dump_pages_from_ordinary_memory() {
        let mut bytes = NoDumpBytes::new().unwrap();
        bytes.write_all(b"fixture-typed-answer").unwrap();
        let ordinary = b"fixture-typed-answer".to_vec();
        assert!(excluded_from_core_dumps(bytes.as_ptr()));
        assert!(!excluded_from_core_dumps(ordinary.as_ptr()));
    }
}
