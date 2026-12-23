//! A world's state in a `static`, without `static mut`.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

/// Holds a world's state between exports.
///
/// ```
/// use seeddesk_theme_sdk::WorldCell;
///
/// static STEPS: WorldCell<u32> = WorldCell::new(0);
/// STEPS.with(|steps| *steps += 1);
/// assert_eq!(STEPS.with(|steps| *steps), Some(1));
/// ```
pub struct WorldCell<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `with` hands the value to one caller at a time, whichever thread it
// is on, and only through a unique reference.
unsafe impl<T: Send> Sync for WorldCell<T> {}

impl<T> WorldCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Runs `use_value` on the state, or answers none when the state is
    /// already in use: a call from within another, or from another thread.
    pub fn with<R>(&self, use_value: impl FnOnce(&mut T) -> R) -> Option<R> {
        struct Release<'a>(&'a AtomicBool);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        if self.taken.swap(true, Ordering::Acquire) {
            return None;
        }
        let _release = Release(&self.taken);
        // SAFETY: `taken` was free and is ours until `_release` drops, so no
        // other reference to the value exists.
        Some(use_value(unsafe { &mut *self.value.get() }))
    }
}
