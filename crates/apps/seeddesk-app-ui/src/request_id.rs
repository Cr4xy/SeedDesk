//! Process-local request identity for app file work.
use std::sync::atomic::{AtomicU64, Ordering};
/// Worker replies remain unique even if a host replaces its App while keeping
/// the old event receiver. This process-local identity is allocated at enqueue,
/// never from an inventory read or a path, and never wraps.
static NEXT_LISTING_REQUEST: AtomicU64 = AtomicU64::new(1);

pub fn allocate_listing_request() -> u64 {
    NEXT_LISTING_REQUEST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .expect("directory listing identity exhausted")
}
