//! User-space BlueZ observation, pairing and owned ordinary controls.
#![forbid(unsafe_code)]
pub mod bluez;
pub mod model;
pub use seeddesk_locale::message_value as service_locale;
/// Both native discovery lease cleanup and its presenter use this duration.
pub const SEARCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
/// Process-unique correlation scopes for controllers, incoming requests and
/// observed backend incarnations. The label grants no file or bus authority.
pub fn next_owner() -> Option<u64> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut next = NEXT.load(Ordering::Relaxed);
    loop {
        let following = next.checked_add(1)?;
        match NEXT.compare_exchange_weak(next, following, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(owner) => return Some(owner),
            Err(observed) => next = observed,
        }
    }
}
