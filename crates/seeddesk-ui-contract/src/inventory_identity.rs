//! Control identities shared by desktop and application inventories.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_BYTES: usize = 128;

/// Validate one published control identity in its complete provider scope.
/// Missing identities are handled by the caller; a present identity must be
/// bounded, contain no control characters, and occur only once in that scope.
pub fn validate<'a>(id: &'a str, seen: &mut BTreeSet<&'a str>) -> Result<(), &'static str> {
    if id.is_empty() || id.len() > MAX_BYTES || id.chars().any(char::is_control) || !seen.insert(id)
    {
        return Err("inventory control ID is empty, oversized, invalid, or duplicated");
    }
    Ok(())
}

// The last issued identity, shared by every registry in this producer process.
static LAST_IDENTITY: AtomicU64 = AtomicU64::new(0);

/// Stable nonzero opaque identities for exact keys, never recycled by any registry in this producer
/// process even after drop.
/// Not unique across processes or restarts, so callers must enforce a provider/process lifetime
/// fence and pick their own reserved namespace.
#[derive(Default)]
pub struct Identities {
    by_key: BTreeMap<String, u64>,
}

impl Identities {
    pub fn get(&self, key: &str) -> Option<u64> {
        self.by_key.get(key).copied()
    }

    /// Reuse a key's identity or admit it with a new process-wide identity.
    /// On exhaustion returns `None` without retaining the new key, while already admitted keys
    /// remain accessible via `get` and `intern`.
    pub fn intern(&mut self, key: &str) -> Option<u64> {
        self.intern_with_allocator(key, &LAST_IDENTITY)
    }

    fn intern_with_allocator(&mut self, key: &str, allocator: &AtomicU64) -> Option<u64> {
        if let Some(identity) = self.get(key) {
            return Some(identity);
        }
        // Relaxed ordering suffices: the counter establishes uniqueness, while
        // each registry's mutable access owns admission and its key storage.
        let mut previous = allocator.load(Ordering::Relaxed);
        let identity = loop {
            let next = previous.checked_add(1)?;
            match allocator.compare_exchange_weak(
                previous,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break next,
                Err(current) => previous = current,
            }
        };
        self.by_key.insert(key.to_owned(), identity);
        Some(identity)
    }
}

#[cfg(test)]
#[path = "inventory_identity_tests.rs"]
mod tests;
