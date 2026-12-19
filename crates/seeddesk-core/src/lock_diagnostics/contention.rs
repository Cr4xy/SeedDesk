//! Contention a test build injects into nonblocking lock acquisitions, on a
//! schedule a seed decides.
//!
//! Code that runs only while another process holds a lock — a pass that finds
//! the janitor busy and looks at nothing, a retry, a wait for the holder to
//! let go — otherwise runs only when the scheduler happens to interleave
//! badly, usually on a loaded host in somebody else's gate. In a test build
//! handed a seed ([`SEED_VARIABLE`]), some nonblocking acquisitions of the
//! purposes whose callers wait contention out
//! ([`ContentionHandling::WaitsOut`]) meet a holder first, in every run.
//!
//! # The holder is real
//!
//! An injected holder is not an answer made up for the caller. Just before
//! the caller's own attempt, it takes the lock exclusively on a second open
//! file description of the same file, as another process would. A guard keeps
//! it held through the caller's syscall and classification; only then does a
//! thread of its own begin the scheduled hold and let go a while later.
//! The caller's attempt then meets it
//! in the kernel, and so does every other: another thread's, another
//! process's, and a `seeddesk_wait::lock_free` wait for the holder to let go.
//! So a caller cannot tell injected contention from real contention, because
//! it is real contention, and a caller that waits the holder out sees it end
//! exactly as it would see a real one end. An answer made up only for the
//! caller would be invisible to such a wait, which would return at once and
//! send the caller straight back into the made-up answer: a caller waiting
//! correctly and one that merely counts its refusals would fail alike.
//!
//! # What it never does
//!
//! - It never changes what a caller sees of a holder that exists. The
//!   injected holder takes the lock only when nobody holds it at all, the
//!   caller included, so a conversion of a lock the caller already holds,
//!   and an acquisition that would have met a real holder anyway, are left
//!   as they are.
//! - It never holds for ever, nor twice in a row. An injected holder lets go
//!   after at most [`LONGEST_HOLD`] following the triggering offer. Once it
//!   has, the next acquisition of
//!   that lock in this process meets no injected holder. A caller that waits
//!   the holder out therefore meets at most one per wait, as it would meet a
//!   peer that was descheduled while holding the lock.
//! - It never touches a blocking acquisition, a purpose whose callers report
//!   contention ([`ContentionHandling::Reports`]), or a file that is not a
//!   regular file or a directory.
//! - It is never in production. It is compiled only into test builds, a
//!   crate's own tests and the test-only `lock-contention` feature
//!   (`src/test_only_features.rs`), and acts only in a process handed a seed.
//!
//! # The schedule
//!
//! Whether an acquisition meets a holder, and for how long, is a pure
//! function of the seed, the acquiring thread's name, the purpose, and how
//! many acquisitions of that purpose threads of that name made in this
//! process before it ([`scheduled_hold`]). libtest names each test's thread
//! after the test, and the Rust test runtime (`scripts/rust_test_runtime.py`)
//! runs each test in a process of its own and prints the seed of a failing
//! run, so rerunning a test with that seed gives each of its threads the same
//! sequence of decisions. Real time still decides how many of a caller's
//! attempts fall inside one hold, as it would with any real holder.

use super::{ContentionHandling, CrossProcessLockPurpose, HeldFlock};
use std::{
    cell::Cell,
    collections::HashMap,
    fs::{File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    sync::{Mutex, OnceLock, PoisonError},
    time::Duration,
};

/// The variable that hands a process its seed, as a decimal number. A process
/// without it, or with anything else in it, injects nothing.
pub const SEED_VARIABLE: &str = "SEEDDESK_LOCK_CONTENTION_SEED";

/// One in this many nonblocking acquisitions of a purpose that waits
/// contention out meets an injected holder, unless [`RATE_VARIABLE`] says
/// otherwise.
pub const RATE: u64 = 8;

/// The variable that sets another rate for a diagnosis, a decimal number from
/// 1 to [`RATE_LIMIT`]: `1` gives every acquisition that may meet a holder
/// one, which finds in one run every test an injected purpose can break.
pub const RATE_VARIABLE: &str = "SEEDDESK_LOCK_CONTENTION_RATE";

pub const RATE_LIMIT: u64 = 1024;

/// The shortest an injected holder holds. Long enough that a caller which
/// looks again at once, counting its refusals, spends any count it was given
/// inside one hold: a refused attempt costs microseconds.
pub const SHORTEST_HOLD: Duration = Duration::from_millis(10);

/// The longest an injected holder holds, as long as a peer descheduled on a
/// loaded host plausibly holds a short lock.
pub const LONGEST_HOLD: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
enum Override {
    Seed(u64),
    Off,
}

thread_local! {
    static OVERRIDE: Cell<Option<Override>> = const { Cell::new(None) };
    static INJECTED: Cell<u64> = const { Cell::new(0) };
}

/// Runs `work` on this thread with `seed`, whatever seed the process was
/// handed, or with no injection at all for `None`; other threads keep the
/// process's seed. For a test that decides its own schedule.
pub fn with_seed<T>(seed: Option<u64>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Override>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.with(|setting| setting.set(self.0));
        }
    }
    let setting = seed.map_or(Override::Off, Override::Seed);
    let _restore = Restore(OVERRIDE.with(|current| current.replace(Some(setting))));
    work()
}

#[must_use]
pub fn seed() -> Option<u64> {
    match OVERRIDE.with(Cell::get) {
        Some(Override::Seed(seed)) => Some(seed),
        Some(Override::Off) => None,
        None => process_seed(),
    }
}

fn process_seed() -> Option<u64> {
    static SEED: OnceLock<Option<u64>> = OnceLock::new();
    *SEED.get_or_init(|| parse_seed(&std::env::var(SEED_VARIABLE).ok()?))
}

#[must_use]
pub fn rate() -> u64 {
    static RATE_SET: OnceLock<u64> = OnceLock::new();
    *RATE_SET.get_or_init(|| {
        std::env::var(RATE_VARIABLE)
            .ok()
            .and_then(|text| parse_seed(&text))
            .filter(|rate| (1..=RATE_LIMIT).contains(rate))
            .unwrap_or(RATE)
    })
}

#[must_use]
pub fn parse_seed(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Returns how long the 0-based `attempt`th nonblocking acquisition of `purpose` on `thread` (use
/// `""` if unnamed) holds an injected lock under `seed` and 1-in-`rate`, or `None`.
#[must_use]
pub fn scheduled_hold(
    seed: u64,
    rate: u64,
    thread: &str,
    purpose: CrossProcessLockPurpose,
    attempt: u64,
) -> Option<Duration> {
    let draw = mix(attempt ^ mix(text_hash(purpose.as_str()) ^ mix(text_hash(thread) ^ mix(seed))));
    let rate = rate.max(1);
    if !draw.is_multiple_of(rate) {
        return None;
    }
    let shortest = millis(SHORTEST_HOLD);
    let span = millis(LONGEST_HOLD) - shortest + 1;
    Some(Duration::from_millis(shortest + (draw / rate) % span))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// SplitMix64's finalizer: every input bit reaches every output bit.
const fn mix(value: u64) -> u64 {
    let mut value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// FNV-1a: stable across builds and runs, unlike the standard hasher.
fn text_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[derive(Debug)]
enum Injected {
    Holding,
    /// Holds the unlocked fd until the next offer so inode reuse cannot consume another file's
    /// exemption.
    LetGo(File),
}

#[derive(Default)]
struct State {
    attempts: HashMap<(String, &'static str), u64>,
    locks: HashMap<(u64, u64), Injected>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    let mut state = STATE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // Reap pins for unlinked files so temporary test locks do not leak fds.
    state.locks.retain(|_, injected| match injected {
        Injected::Holding => true,
        Injected::LetGo(pin) => pin.metadata().is_ok_and(|metadata| metadata.nlink() != 0),
    });
    state
}

/// Count of injected holders met on this thread only; kept thread-local so parallel test threads
/// sharing a process seed do not pollute each other's counts.
#[must_use]
pub fn injected_holders() -> u64 {
    INJECTED.with(Cell::get)
}

pub(super) fn before_offer(file: &File, purpose: CrossProcessLockPurpose) -> Option<OfferGuard> {
    if purpose.contention() != ContentionHandling::WaitsOut {
        return None;
    }
    let seed = seed()?;
    let Ok(metadata) = file.metadata() else {
        return None;
    };
    if !metadata.is_file() && !metadata.is_dir() {
        return None;
    }
    let lock = (metadata.dev(), metadata.ino());
    let current = std::thread::current();
    let thread = current.name().unwrap_or("");
    let mut state = state();
    let attempt = {
        let count = state
            .attempts
            .entry((thread.to_owned(), purpose.as_str()))
            .or_insert(0);
        let attempt = *count;
        *count += 1;
        attempt
    };
    match state.locks.get(&lock) {
        Some(Injected::Holding) => return None,
        Some(Injected::LetGo(_)) => {
            state.locks.remove(&lock);
            return None;
        }
        None => {}
    }
    let hold = scheduled_hold(seed, rate(), thread, purpose, attempt)?;
    let holder = take_beside(file)?;
    state.locks.insert(lock, Injected::Holding);
    INJECTED.with(|injected| injected.set(injected.get() + 1));
    drop(state);
    Some(OfferGuard {
        lock,
        hold,
        holder: Some(holder),
    })
}

/// Keeps the injected lock held across the caller's syscall before starting the timed hold thread.
pub(super) struct OfferGuard {
    lock: (u64, u64),
    hold: Duration,
    holder: Option<HeldFlock>,
}

impl OfferGuard {
    fn release_with(&mut self, spawn: impl FnOnce(HeldFlock, (u64, u64), Duration) -> bool) {
        let Some(holder) = self.holder.take() else {
            return;
        };
        if !spawn(holder, self.lock, self.hold) {
            // A failed spawn drops the closure and its holder. Clear the
            // bookkeeping as well, so later offers can still be injected.
            let_go(self.lock, None);
        }
    }
}

impl Drop for OfferGuard {
    fn drop(&mut self) {
        self.release_with(|holder, lock, hold| {
            std::thread::Builder::new()
                .name("lock contention".to_owned())
                .spawn(move || {
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt an injected holder stands for a peer
                    // descheduled while holding a lock, without a wake event.
                    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(hold));
                    let_go(lock, Some(holder));
                })
                .is_ok()
        });
    }
}

/// Lets go of an injected holder, and owes the lock's next acquisition a
/// look without one: both at once, so no acquisition decides in between.
fn let_go(lock: (u64, u64), holder: Option<HeldFlock>) {
    let mut state = state();
    let pin = holder
        .as_ref()
        .and_then(|holder| holder.file().try_clone().ok());
    if let Some(holder) = holder {
        let _ = holder.release();
    }
    if let Some(pin) = pin.filter(|pin| pin.metadata().is_ok_and(|metadata| metadata.nlink() != 0))
    {
        state.locks.insert(lock, Injected::LetGo(pin));
    } else {
        state.locks.remove(&lock);
    }
}

/// Takes the lock on `file` on a description of its own, as another process
/// would: only when nobody holds it at all.
fn take_beside(file: &File) -> Option<HeldFlock> {
    let other = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY)
        // descriptor-path: in-process this process reopens its own lock file for a second
        // description
        .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .ok()?;
    // The raw call rather than `acquire_flock`, which would inject into the
    // injection.
    #[allow(clippy::disallowed_methods)]
    let taken = unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    taken.then(|| HeldFlock::new(other))
}

#[cfg(test)]
mod tests {
    use super::super::{acquire_flock, LockAttempt, LockMode};
    use super::*;
    use std::io;

    const JANITOR: CrossProcessLockPurpose = CrossProcessLockPurpose::TranscriptStageJanitor;

    fn lock_file(directory: &tempfile::TempDir, name: &str) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.path().join(name))
            .unwrap()
    }

    fn seed_holding_first(thread: &str, purpose: CrossProcessLockPurpose) -> (u64, Duration) {
        (0..)
            .find_map(|seed| {
                scheduled_hold(seed, rate(), thread, purpose, 0).map(|hold| (seed, hold))
            })
            .unwrap()
    }

    /// Runs `work` on a fresh thread called `name`, so its attempts are
    /// counted from zero whatever this test's own thread did.
    fn on_thread<T: Send + 'static>(name: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(work)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn the_schedule_is_a_pure_function_of_seed_thread_purpose_and_attempt() {
        let schedule = |seed: u64, thread: &str, purpose| {
            (0..512)
                .map(|attempt| scheduled_hold(seed, RATE, thread, purpose, attempt))
                .collect::<Vec<_>>()
        };
        let first = schedule(7, "a test", JANITOR);
        assert_eq!(first, schedule(7, "a test", JANITOR));
        assert_ne!(first, schedule(8, "a test", JANITOR));
        assert_ne!(first, schedule(7, "another test", JANITOR));
        assert_ne!(
            first,
            schedule(7, "a test", CrossProcessLockPurpose::TranscriptStageWriter)
        );
    }

    #[test]
    fn about_one_in_rate_acquisitions_meets_a_holder_within_the_bounds() {
        let attempts = 64 * 1024;
        let holds = (0..attempts)
            .filter_map(|attempt| scheduled_hold(3, RATE, "a test", JANITOR, attempt))
            .collect::<Vec<_>>();
        let expected = attempts / RATE;
        let tolerance = expected / 10;
        let count = u64::try_from(holds.len()).unwrap();
        assert!(
            count.abs_diff(expected) < tolerance,
            "{count} holds in {attempts} attempts"
        );
        assert!(holds
            .iter()
            .all(|hold| (SHORTEST_HOLD..=LONGEST_HOLD).contains(hold)));
        assert!(holds.contains(&SHORTEST_HOLD) && holds.contains(&LONGEST_HOLD));
    }

    #[test]
    fn a_rate_of_one_gives_every_acquisition_a_holder() {
        assert!((0..256).all(|attempt| scheduled_hold(9, 1, "a test", JANITOR, attempt).is_some()));
    }

    #[test]
    fn only_a_decimal_number_is_a_seed() {
        assert_eq!(parse_seed("0"), Some(0));
        assert_eq!(parse_seed("18446744073709551615"), Some(u64::MAX));
        for text in ["", "off", "-1", " 1", "0x10", "18446744073709551616"] {
            assert_eq!(parse_seed(text), None, "{text:?}");
        }
    }

    /// Guards against filesystem inode-number reuse after fixture deletion: a released holder pins
    /// its inode until its owed unobstructed offer, and unlinking reaps the pin instead of
    /// transferring the exemption.
    #[test]
    fn a_released_holders_inode_is_pinned_until_an_offer_or_unlink() {
        fn descriptors(identity: (u64, u64)) -> usize {
            std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(Result::ok)
                .filter_map(|entry| std::fs::metadata(entry.path()).ok())
                .filter(|metadata| (metadata.dev(), metadata.ino()) == identity)
                .count()
        }

        let directory = tempfile::tempdir().unwrap();
        for consume in [true, false] {
            let name = if consume {
                "offered.lock"
            } else {
                "deleted.lock"
            };
            let path = directory.path().join(name);
            let file = lock_file(&directory, name);
            let metadata = file.metadata().unwrap();
            let identity = (metadata.dev(), metadata.ino());
            let_go(identity, Some(take_beside(&file).unwrap()));
            drop(file);
            assert_eq!(descriptors(identity), 1, "the released inode stays pinned");
            if consume {
                let file = lock_file(&directory, name);
                let held = with_seed(None, || {
                    HeldFlock::acquire(file, super::super::LockMode::Exclusive, true, JANITOR)
                })
                .unwrap()
                .expect("the pin keeps no kernel lock");
                let _ = with_seed(Some(0), || before_offer(held.file(), JANITOR));
                assert_eq!(descriptors(identity), 1, "the next offer releases the pin");
                drop(held);
            } else {
                std::fs::remove_file(path).unwrap();
                drop(state());
                assert_eq!(
                    descriptors(identity),
                    0,
                    "an unlinked fixture releases the pin"
                );
            }
        }
    }

    // Probes the primitive itself, which the injection is part of.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_scheduled_acquisition_meets_a_real_holder_that_lets_go_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("janitor.lock");
        let file = lock_file(&directory, "janitor.lock");
        let (seed, _) = seed_holding_first("lets go once", JANITOR);
        on_thread("lets go once", move || {
            with_seed(Some(seed), || {
                let before = injected_holders();
                assert_eq!(
                    acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap(),
                    LockAttempt::Contended
                );
                assert_eq!(injected_holders(), before + 1);
                let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
                assert!(seeddesk_wait::lock_free(&path, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                })
                .unwrap());
                // And the attempt after it let go meets nobody, whatever the
                // schedule says of it.
                assert_eq!(
                    acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap(),
                    LockAttempt::Acquired
                );
                assert_eq!(injected_holders(), before + 1);
            });
        });
    }

    #[test]
    fn an_offer_guard_retains_real_contention_until_classification() {
        let directory = tempfile::tempdir().unwrap();
        let file = lock_file(&directory, "guard.lock");
        let path = directory.path().join("guard.lock");
        let (seed, _) = seed_holding_first("retained offer", JANITOR);
        on_thread("retained offer", move || {
            with_seed(Some(seed), || {
                let guard = before_offer(&file, JANITOR).unwrap();
                // Probe through an independent description, without injection.
                // No clock or release thread can make this verdict change.
                let peer = lock_file(&directory, "guard.lock");
                let observed = with_seed(None, || {
                    HeldFlock::acquire(peer, LockMode::Exclusive, true, JANITOR)
                })
                .unwrap();
                assert!(matches!(observed, Err((_, LockAttempt::Contended))));
                assert!(matches!(
                    state().locks.get(&guard.lock),
                    Some(Injected::Holding)
                ));
                drop(guard);
                let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
                assert!(seeddesk_wait::lock_free(&path, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                })
                .unwrap());
                let count = injected_holders();
                let held = HeldFlock::acquire(file, LockMode::Exclusive, true, JANITOR)
                    .unwrap()
                    .expect("the released offer can be acquired");
                assert_eq!(injected_holders(), count, "the next offer is exempt");
                drop(held);
            })
        });
    }

    #[test]
    fn a_failed_offer_release_spawn_frees_the_holder_and_bookkeeping() {
        let directory = tempfile::tempdir().unwrap();
        let file = lock_file(&directory, "spawn.lock");
        let (seed, _) = seed_holding_first("failed release spawn", JANITOR);
        on_thread("failed release spawn", move || {
            with_seed(Some(seed), || {
                let mut guard = before_offer(&file, JANITOR).unwrap();
                let identity = guard.lock;
                guard.release_with(|holder, _, _| {
                    drop(holder);
                    false
                });
                drop(guard);
                assert!(!state().locks.contains_key(&identity));
                assert!(
                    take_beside(&file).is_some(),
                    "failed spawning releases the kernel lock"
                );
            })
        });
    }

    // Tests run in parallel threads of one process under one seed: a count
    // that another thread's acquisitions reach lands between their readings.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn another_threads_injected_holder_never_counts_on_this_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("elsewhere.lock");
        let file = lock_file(&directory, "elsewhere.lock");
        let (seed, _) = seed_holding_first("elsewhere", JANITOR);
        let before = injected_holders();
        let met = on_thread("elsewhere", move || {
            with_seed(Some(seed), || {
                let before = injected_holders();
                assert_eq!(
                    acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap(),
                    LockAttempt::Contended
                );
                let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
                assert!(seeddesk_wait::lock_free(&path, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                })
                .unwrap());
                assert_eq!(
                    acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap(),
                    LockAttempt::Acquired
                );
                injected_holders() - before
            })
        });
        assert_eq!(met, 1);
        assert_eq!(injected_holders(), before);
    }

    // Probes the primitive itself, which the injection is part of.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_holder_that_exists_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let held = lock_file(&directory, "held.lock");
        let file = lock_file(&directory, "held.lock");
        let (seed, _) = seed_holding_first("left alone", JANITOR);
        // A real holder through another description: the scheduled attempt
        // meets it, and no injected holder takes its place once it let go.
        assert_eq!(
            with_seed(None, || acquire_flock(
                &held,
                LockMode::Shared,
                true,
                JANITOR
            ))
            .unwrap(),
            LockAttempt::Acquired
        );
        let (contended, injected) = on_thread("left alone", move || {
            with_seed(Some(seed), || {
                let before = injected_holders();
                let attempt = acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap();
                (attempt, injected_holders() - before)
            })
        });
        assert_eq!(contended, LockAttempt::Contended);
        assert_eq!(injected, 0);
    }

    // Probes the primitive itself, which the injection is part of.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_lock_the_caller_holds_is_converted_as_it_would_be() {
        let directory = tempfile::tempdir().unwrap();
        let file = lock_file(&directory, "converted.lock");
        let (seed, _) = seed_holding_first("converter", JANITOR);
        let converted = on_thread("converter", move || {
            with_seed(None, || {
                acquire_flock(&file, LockMode::Shared, true, JANITOR).unwrap();
            });
            // The caller's own shared lock keeps the injected holder out, so
            // the scheduled conversion is the kernel's alone.
            with_seed(Some(seed), || {
                acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap()
            })
        });
        assert_eq!(converted, LockAttempt::Acquired);
    }

    // Probes the primitive itself, which the injection is part of.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn blocking_acquisitions_and_reporting_purposes_never_meet_one() {
        let reporting = CrossProcessLockPurpose::MergeManagerSingletonProbe;
        assert!(matches!(
            reporting.contention(),
            ContentionHandling::Reports(_)
        ));
        let directory = tempfile::tempdir().unwrap();
        let file = lock_file(&directory, "refusing.lock");
        let (seed, _) = seed_holding_first("refuser", reporting);
        let (blocking_seed, _) = seed_holding_first("blocker", JANITOR);
        let reported = on_thread("refuser", move || {
            with_seed(Some(seed), || -> io::Result<_> {
                let attempt = acquire_flock(&file, LockMode::Exclusive, true, reporting)?;
                super::super::release_flock(&file)?;
                Ok(attempt)
            })
        });
        assert_eq!(reported.unwrap(), LockAttempt::Acquired);
        let file = lock_file(&directory, "blocking.lock");
        let (blocked, injected) = on_thread("blocker", move || {
            with_seed(Some(blocking_seed), || {
                let before = injected_holders();
                let attempt = acquire_flock(&file, LockMode::Exclusive, false, JANITOR);
                (attempt, injected_holders() - before)
            })
        });
        assert_eq!(blocked.unwrap(), LockAttempt::Acquired);
        assert_eq!(injected, 0);
    }

    // Probes the primitive itself, which the injection is part of.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_thread_without_a_seed_meets_nobody() {
        let directory = tempfile::tempdir().unwrap();
        let file = lock_file(&directory, "unseeded.lock");
        let attempts = on_thread("unseeded", move || {
            with_seed(None, || {
                (0..64)
                    .map(|_| {
                        let attempt =
                            acquire_flock(&file, LockMode::Exclusive, true, JANITOR).unwrap();
                        super::super::release_flock(&file).unwrap();
                        attempt
                    })
                    .collect::<Vec<_>>()
            })
        });
        assert!(attempts
            .iter()
            .all(|attempt| *attempt == LockAttempt::Acquired));
    }
}
