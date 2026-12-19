//! Fallible allocation and available-memory admission shared by readers.
use std::fmt;

/// The most a request may be before `/proc/meminfo` is read for it. Below
/// this a picture costs nothing to admit, and a machine without this much
/// free fails at the allocation itself.
pub const CONSULTED_ABOVE: u64 = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// Its width and height, when they are known before it is read.
    pub size: Option<(u32, u32)>,
    pub needed: u64,
    pub free: Option<u64>,
}

impl fmt::Display for Shortfall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let needed = crate::formatting::size(self.needed);
        match self.size {
            Some((width, height)) => write!(
                formatter,
                "the {width} by {height} picture needs about {needed} of memory"
            )?,
            None => write!(formatter, "the picture needs about {needed} of memory")?,
        }
        match self.free {
            Some(free) => write!(
                formatter,
                ", but only {} is free",
                crate::formatting::size(free)
            ),
            None => formatter.write_str(", which is more than is free"),
        }
    }
}

pub fn free() -> Option<u64> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(free) = injected::free() {
        return free;
    }
    available(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// `MemAvailable` in a `/proc/meminfo`, in bytes.
fn available(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// Rejects requests above CONSULTED_ABOVE when needed exceeds free memory.
/// Small requests (<= 8 MiB) and systems without MemAvailable pass through and let allocation
/// decide.
pub fn admit(size: Option<(u32, u32)>, needed: u64) -> Result<(), Shortfall> {
    if needed <= CONSULTED_ABOVE {
        return Ok(());
    }
    match free() {
        Some(free) if needed > free => Err(Shortfall {
            size,
            needed,
            free: Some(free),
        }),
        _ => Ok(()),
    }
}

pub fn reserve<T>(
    values: &mut Vec<T>,
    count: usize,
    size: Option<(u32, u32)>,
) -> Result<(), Shortfall> {
    let needed = u64::try_from(count)
        .unwrap_or(u64::MAX)
        .saturating_mul(std::mem::size_of::<T>() as u64);
    admit(size, needed)?;
    let refused = |_| Shortfall {
        size,
        needed,
        free: free(),
    };
    #[cfg(any(test, feature = "test-support"))]
    if injected::refuses(needed) {
        return Err(refused(()));
    }
    values.try_reserve_exact(count).map_err(|_| refused(()))
}

pub fn copy<T: Clone>(values: &[T], size: Option<(u32, u32)>) -> Result<Vec<T>, Shortfall> {
    let mut copied = Vec::new();
    reserve(&mut copied, values.len(), size)?;
    copied.extend_from_slice(values);
    Ok(copied)
}

/// Free memory as a test states it, on the test's own thread.
#[cfg(any(test, feature = "test-support"))]
mod injected {
    use std::cell::Cell;

    thread_local! {
        static FREE: Cell<Option<Option<u64>>> = const { Cell::new(None) };
        static LARGEST: Cell<u64> = const { Cell::new(0) };
    }

    pub(super) fn free() -> Option<Option<u64>> {
        FREE.with(Cell::get)
    }

    pub(super) fn refuses(bytes: u64) -> bool {
        LARGEST.with(|largest| largest.set(largest.get().max(bytes)));
        matches!(free(), Some(Some(free)) if bytes > free)
    }

    pub(super) fn replace(free: Option<Option<u64>>) -> Option<Option<u64>> {
        LARGEST.with(|largest| largest.set(0));
        FREE.with(|cell| cell.replace(free))
    }

    pub(super) fn largest() -> u64 {
        LARGEST.with(Cell::get)
    }
}

/// Overrides reported free memory on this thread for testing; None simulates unknown MemAvailable.
/// reserve refuses requests above the stated limit as a full machine would without actually
/// allocating.
#[cfg(any(test, feature = "test-support"))]
pub fn with_free<T>(free: Option<u64>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Option<u64>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            injected::replace(self.0);
        }
    }
    let _restore = Restore(injected::replace(Some(free)));
    work()
}

/// In test builds, panics if a request above CONSULTED_ABOVE runs without with_free on this thread
/// so tests never depend on host /proc/meminfo.
/// No-op in product builds.
pub fn require_stated(needed: u64) {
    #[cfg(any(test, feature = "test-support"))]
    assert!(
        needed <= CONSULTED_ABOVE || injected::free().is_some(),
        "a request of {needed} bytes would read the machine's free memory: \
         state it with memory::with_free"
    );
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = needed;
}

/// The largest allocation [`reserve`] has tried on this thread since the
/// innermost [`with_free`] began.
#[cfg(any(test, feature = "test-support"))]
pub fn largest_attempt() -> u64 {
    injected::largest()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn available_memory_is_read_in_bytes_and_swap_is_not_counted() {
        let meminfo = "MemTotal:       32000000 kB\nMemFree:  1 kB\n\
                       MemAvailable:   16000000 kB\nSwapFree: 99999999 kB\n";
        assert_eq!(available(meminfo), Some(16_000_000 * 1024));
        assert_eq!(available("MemTotal: 1 kB\n"), None);
        assert_eq!(available("MemAvailable: lots\n"), None);
    }

    #[test]
    fn a_request_past_the_free_memory_is_refused_with_both_amounts() {
        with_free(Some(5 * GIB), || {
            assert_eq!(admit(Some((10, 10)), 4 * GIB), Ok(()));
            assert_eq!(
                admit(Some((40_000, 40_000)), 13 * GIB),
                Err(Shortfall {
                    size: Some((40_000, 40_000)),
                    needed: 13 * GIB,
                    free: Some(5 * GIB),
                })
            );
        });
    }

    #[test]
    fn small_requests_and_an_unknown_amount_are_let_through() {
        with_free(Some(0), || {
            assert_eq!(admit(None, CONSULTED_ABOVE), Ok(()));
            assert!(admit(None, CONSULTED_ABOVE + 1).is_err());
        });
        with_free(None, || assert_eq!(admit(None, u64::MAX), Ok(())));
    }

    #[test]
    fn a_large_allocation_is_refused_before_it_is_tried() {
        with_free(Some(GIB), || {
            let mut values: Vec<u32> = Vec::new();
            let refused = reserve(&mut values, (GIB / 2) as usize, Some((1, 1)));
            assert_eq!(
                refused,
                Err(Shortfall {
                    size: Some((1, 1)),
                    needed: 2 * GIB,
                    free: Some(GIB),
                })
            );
            assert_eq!(largest_attempt(), 0, "refused before it was tried");
            assert_eq!(copy(&[1_u8, 2, 3], None), Ok(vec![1, 2, 3]));
            assert_eq!(largest_attempt(), 3);
        });
    }

    #[test]
    fn a_refused_allocation_says_how_much_it_needed_and_what_was_free() {
        // Too small to ask about first, so the allocation itself is refused,
        // as a machine with only a kibibyte free would refuse it.
        with_free(Some(1024), || {
            assert_eq!(
                copy(&[0_u32; 1024], Some((32, 32))),
                Err(Shortfall {
                    size: Some((32, 32)),
                    needed: 4096,
                    free: Some(1024),
                })
            );
        });
    }

    #[test]
    #[should_panic(expected = "memory::with_free")]
    fn a_large_request_on_a_thread_that_stated_nothing_fails() {
        require_stated(9 << 20);
    }

    #[test]
    fn a_stated_or_small_request_passes_the_requirement() {
        require_stated(CONSULTED_ABOVE);
        with_free(None, || require_stated(9 << 20));
        with_free(Some(0), || require_stated(u64::MAX));
    }

    #[test]
    fn a_shortfall_reads_as_a_sentence_with_its_sizes() {
        let shortfall = Shortfall {
            size: Some((40_000, 40_000)),
            needed: 12_800_000_000,
            free: Some(5_100_000_000),
        };
        let sentence = shortfall.to_string();
        assert!(
            sentence.starts_with("the 40000 by 40000 picture"),
            "{sentence}"
        );
        assert!(
            sentence.contains("13 GB") && sentence.contains("5.1 GB"),
            "{sentence}"
        );
        let unknown = Shortfall {
            size: None,
            free: None,
            ..shortfall
        };
        assert!(unknown.to_string().ends_with("more than is free"));
    }
}
