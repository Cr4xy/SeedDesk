//! Wipe caller-owned private bytes before release or reuse. Covers only the current buffer; prior
//! allocations, spare capacity, other copies, registers, and swapped pages are outside scope, so
//! callers remain responsible for each retained copy.

use std::sync::atomic::{compiler_fence, Ordering};

/// Volatile stores and a SeqCst compiler fence prevent dead-store elimination before buffer drop or
/// reuse.
pub fn zero_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: the exclusive reference names a live, aligned, writable byte.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Overwrite the string's current bytes and clear it without allocating or changing capacity. Does
/// not reach contents removed by prior truncation or allocations left behind by growth.
pub fn wipe_text(text: &mut String) {
    // SAFETY: zero_bytes writes only ASCII NULs, leaving valid UTF-8 of the
    // original length. It cannot unwind partway through a multibyte character.
    unsafe { zero_bytes(text.as_mut_vec()) };
    text.clear();
}

/// Append without leaving initialized private bytes in an allocation freed
/// by growth. Reserve the replacement first; refusal leaves `bytes` intact.
/// Capacity grows geometrically, without imposing a content-size cap.
pub fn try_extend_bytes(
    bytes: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<(), std::collections::TryReserveError> {
    let needed = bytes
        .len()
        .checked_add(chunk.len())
        .ok_or_else(capacity_error)?;
    if needed > bytes.capacity() {
        let capacity = needed.max(bytes.capacity().checked_mul(2).unwrap_or(needed));
        let replacement = prepared_replacement(bytes, capacity)?;
        *bytes = replacement;
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

fn capacity_error() -> std::collections::TryReserveError {
    Vec::<u8>::new()
        .try_reserve_exact(usize::MAX)
        .expect_err("a byte vector cannot exceed isize::MAX bytes")
}

fn prepared_replacement(
    bytes: &mut [u8],
    capacity: usize,
) -> Result<Vec<u8>, std::collections::TryReserveError> {
    let mut replacement = Vec::new();
    replacement.try_reserve_exact(capacity.max(bytes.len()))?;
    replacement.extend_from_slice(bytes);
    zero_bytes(bytes);
    Ok(replacement)
}

#[cfg(test)]
mod tests;
