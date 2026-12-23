//! Background directory sizing: never follows symlinks (avoids loops), stays on starting st_dev
//! (keeps /proc out of /), and flags unreadable/cutoff walks as incomplete floors.
//! Shows cached size_memory estimates immediately, hides live totals until final or >= remembered
//! to avoid shrink-regrow flicker, and prioritizes unremembered dirs.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::size_memory::{Learned, Remembered, SizeMemory, Walk, REMEMBERED_ITEMS};
use crate::widget::WidgetSource;
use crate::widget_source;

/// How deep a directory may be walked. Far past any real tree, and a stop for
/// one that has been made to have no bottom.
const MAX_DEPTH: usize = 64;
const PROGRESS: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub path: PathBuf,
    /// The window's generation when it was asked for. A job older than the
    /// window's current generation is about a directory nobody is looking at
    /// any more, and is dropped rather than walked.
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Measured {
    pub path: PathBuf,
    pub bytes: u64,
    /// How many files and directories have been counted.
    pub items: u64,
    pub done: bool,
    /// Whether everything under it could be read. When it is false the number
    /// is a floor: something was unreadable, on another filesystem, or nested
    /// deeper than a tree is walked.
    pub complete: bool,
    /// Whether this is what an earlier walk found rather than this one: shown
    /// as an estimate while the directory is walked again. Never `done`.
    pub remembered: bool,
    pub generation: u64,
}

pub const SIZE_DEFINITION: WidgetSource = widget_source!(Definition);

/// Walks path with progress callbacks, returning None if current advances past generation
/// (cancelling stale work mid-walk).
pub fn measure(
    path: &Path,
    generation: u64,
    current: &AtomicU64,
    progress: &mut dyn FnMut(Measured) -> bool,
) -> Option<Measured> {
    measure_with_clock(
        path,
        generation,
        current,
        progress,
        &mut Instant::now,
        &mut |_| {},
    )
}

fn measure_with_clock(
    path: &Path,
    generation: u64,
    current: &AtomicU64,
    progress: &mut dyn FnMut(Measured) -> bool,
    clock: &mut dyn FnMut() -> Instant,
    found: &mut dyn FnMut(Learned),
) -> Option<Measured> {
    struct Open {
        path: PathBuf,
        reader: fs::ReadDir,
        depth: usize,
        bytes: u64,
        items: u64,
        /// How many entries the walk had met when it came here.
        began: u64,
        /// Whether a file below was left out because the walk had already
        /// counted it outside this directory, which by itself holds more.
        shared: bool,
    }

    let root = fs::symlink_metadata(path).ok()?;
    if !root.is_dir() {
        return Some(Measured {
            path: path.to_path_buf(),
            bytes: root.len(),
            items: 1,
            done: true,
            complete: true,
            remembered: false,
            generation,
        });
    }
    let device = root.dev();
    let mut bytes: u64 = 0;
    let mut items: u64 = 0;
    let mut complete = true;
    // The files with several names met so far, and when: the same bytes are
    // counted once. A file with one name, as nearly all are, costs nothing.
    let mut linked: HashMap<u64, u64> = HashMap::new();
    let mut said = clock();
    let mut open = Vec::new();
    if current.load(Ordering::Relaxed) != generation {
        return None;
    }
    match fs::read_dir(path) {
        Ok(reader) => open.push(Open {
            path: path.to_path_buf(),
            reader,
            depth: 0,
            bytes: 0,
            items: 0,
            began: 0,
            shared: false,
        }),
        Err(_) => complete = false,
    }

    // Depth first, one reader open for each level: a directory is finished
    // the moment its reader runs out, which is when what it holds is known
    // and worth remembering by itself.
    while let Some(directory) = open.last_mut() {
        let Some(entry) = directory.reader.next() else {
            let finished = open.pop().expect("the directory being read");
            if let Some(parent) = open.last_mut() {
                parent.bytes = parent.bytes.saturating_add(finished.bytes);
                parent.items = parent.items.saturating_add(finished.items);
                if finished.items >= REMEMBERED_ITEMS && !finished.shared {
                    found(Learned {
                        path: finished.path,
                        bytes: finished.bytes,
                        items: finished.items,
                    });
                }
            }
            continue;
        };
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        // Never follows a link, so a link into a parent is a few bytes
        // rather than a walk that never ends.
        let Ok(data) = entry.metadata() else {
            complete = false;
            continue;
        };
        items += 1;
        directory.items += 1;
        if data.is_dir() {
            if data.dev() != device || directory.depth + 1 > MAX_DEPTH {
                complete = false;
            } else {
                let depth = directory.depth + 1;
                if current.load(Ordering::Relaxed) != generation {
                    return None;
                }
                match fs::read_dir(entry.path()) {
                    Ok(reader) => open.push(Open {
                        path: entry.path(),
                        reader,
                        depth,
                        bytes: 0,
                        items: 0,
                        began: items,
                        shared: false,
                    }),
                    Err(_) => complete = false,
                }
            }
        } else {
            let before = (data.nlink() > 1 && data.dev() == device)
                .then(|| linked.insert(data.ino(), items))
                .flatten();
            if let Some(first) = before {
                linked.insert(data.ino(), first);
                for directory in open.iter_mut().filter(|open| open.began >= first) {
                    directory.shared = true;
                }
            } else {
                bytes = bytes.saturating_add(data.len());
                directory.bytes = directory.bytes.saturating_add(data.len());
            }
        }
        let now = clock();
        if now.saturating_duration_since(said) >= PROGRESS {
            said = now;
            if current.load(Ordering::Relaxed) != generation {
                return None;
            }
            let carried = progress(Measured {
                path: path.to_path_buf(),
                bytes,
                items,
                done: false,
                complete: false,
                remembered: false,
                generation,
            });
            if !carried {
                return None;
            }
        }
    }

    Some(Measured {
        path: path.to_path_buf(),
        bytes,
        items,
        done: true,
        complete,
        remembered: false,
        generation,
    })
}

/// Measures path and persists totals to memory for path and any subdir with >= REMEMBERED_ITEMS,
/// keeping finished subdirs even if the overall walk is abandoned.
pub fn measure_remembering(
    path: &Path,
    generation: u64,
    current: &AtomicU64,
    progress: &mut dyn FnMut(Measured) -> bool,
    memory: &SizeMemory,
) -> Option<Measured> {
    let mut found = Vec::new();
    let measured = measure_with_clock(
        path,
        generation,
        current,
        progress,
        &mut Instant::now,
        &mut |learned| found.push(learned),
    );
    let walk = match &measured {
        Some(measured) => Walk::Finished {
            bytes: measured.bytes,
            items: measured.items,
        },
        None if fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Walk::Gone
        }
        None => Walk::Abandoned,
    };
    memory.learned(path, walk, &found, Instant::now());
    measured
}

/// One admitted directory row, tied to the source snapshot rather than an
/// unbounded UI path set. The frontier owns at most its configured batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedJob {
    pub path: PathBuf,
    pub generation: u64,
    pub row: u64,
    pub session: crate::listing_model::FactsSession,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkJob {
    Prepared(PreparedJob),
    Legacy(Job),
}
impl WorkJob {
    pub fn path(&self) -> &Path {
        match self {
            Self::Prepared(job) => &job.path,
            Self::Legacy(job) => &job.path,
        }
    }
    fn generation(&self) -> u64 {
        match self {
            Self::Prepared(job) => job.generation,
            Self::Legacy(job) => job.generation,
        }
    }
    fn session(&self) -> Option<(&crate::listing_model::FactsSession, u64)> {
        match self {
            Self::Prepared(job) => Some((&job.session, job.row)),
            Self::Legacy(_) => None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparedReport {
    LegacyMeasured(Measured),
    Changed(crate::listing_model::FactsSession),
    /// Everything left of this frontier already shows a remembered total and
    /// is only being checked again, so it may be cancelled for a directory
    /// that shows nothing. Sent once, before the first such walk.
    Rechecking(crate::size_frontier::Token),
    Drained(crate::size_frontier::Token),
    Stopped,
}

/// Runs at most one accepted frontier plus one old active lease; callers retry Busy batches for
/// their current viewport and hold accepted tokens until matching Drained.
/// Source session stores accepted facts before acknowledging a ticket, independent of UI receipt.
pub fn spawn_prepared(
    current: Arc<AtomicU64>,
    bound: std::num::NonZeroUsize,
    send: impl Fn(PreparedReport) -> bool + Send + 'static,
) -> Arc<crate::size_frontier::Frontier<WorkJob>> {
    let jobs = Arc::new(crate::size_frontier::Frontier::new(bound));
    let taking = jobs.clone();
    if std::thread::Builder::new()
        .name("file-explorer-sizes".into())
        .spawn(move || run_prepared(&taking, &current, &send))
        .is_err()
    {
        jobs.close();
    }
    jobs
}

fn run_prepared(
    jobs: &crate::size_frontier::Frontier<WorkJob>,
    current: &AtomicU64,
    send: &dyn Fn(PreparedReport) -> bool,
) {
    let memory = SizeMemory::global();
    run_prepared_with(
        jobs,
        current,
        send,
        &mut |paths| memory.recall(paths),
        &mut |job, progress| {
            measure_remembering(job.path(), job.generation(), current, progress, memory)
        },
        &mut |idle| memory.settle(idle, Instant::now()),
    );
}
type SizeReader<'a> =
    dyn FnMut(&WorkJob, &mut dyn FnMut(Measured) -> bool) -> Option<Measured> + 'a;
type SizeRecall<'a> = dyn FnMut(&[PathBuf]) -> Vec<Option<Remembered>> + 'a;

fn run_prepared_with(
    jobs: &crate::size_frontier::Frontier<WorkJob>,
    current: &AtomicU64,
    send: &dyn Fn(PreparedReport) -> bool,
    recall: &mut SizeRecall<'_>,
    read: &mut SizeReader<'_>,
    settle: &mut dyn FnMut(bool),
) {
    struct Retirement<'a> {
        jobs: &'a crate::size_frontier::Frontier<WorkJob>,
        send: &'a dyn Fn(PreparedReport) -> bool,
    }
    impl Drop for Retirement<'_> {
        fn drop(&mut self) {
            self.jobs.close();
            (self.send)(PreparedReport::Stopped);
        }
    }
    let _retirement = Retirement { jobs, send };
    // The frontier whose remembered totals were already shown, and those
    // totals: a walk's own number stays hidden until it is final or larger.
    let mut recalled: Option<crate::size_frontier::Token> = None;
    let mut remembered: std::collections::HashMap<PathBuf, u64> = Default::default();
    let mut rechecking: Option<crate::size_frontier::Token> = None;
    while let Some(mut work) = jobs.take() {
        let mut carried = true;
        if recalled.as_ref() != Some(work.ticket.frontier()) {
            // A whole page shows what is remembered of it at once, before
            // the first of its folders is walked.
            recalled = Some(work.ticket.frontier().clone());
            remembered.clear();
            let current_for = |job: &WorkJob| {
                job.generation() == work.generation
                    && current.load(Ordering::Relaxed) == job.generation()
                    && job.session().is_none_or(|(session, row)| {
                        !session.closed() && session.completed(row).is_ok_and(|done| !done)
                    })
            };
            let batch: Vec<WorkJob> = std::iter::once(work.item.clone())
                .chain(jobs.waiting())
                .filter(|job| current_for(job))
                .collect();
            let paths: Vec<PathBuf> = batch.iter().map(|job| job.path().to_path_buf()).collect();
            for (job, known) in batch.iter().zip(recall(&paths)) {
                let Some(known) = known else {
                    continue;
                };
                remembered.insert(job.path().to_path_buf(), known.bytes);
                let value = Measured {
                    path: job.path().to_path_buf(),
                    bytes: known.bytes,
                    items: known.items,
                    done: false,
                    complete: false,
                    remembered: true,
                    generation: job.generation(),
                };
                carried = match job.session() {
                    Some((session, row)) => {
                        let notify = session
                            .record_measurement(row, &value)
                            .unwrap_or_else(|_| session.wake());
                        !notify || send(PreparedReport::Changed(session.clone()))
                    }
                    None => send(PreparedReport::LegacyMeasured(value)),
                };
                if !carried {
                    break;
                }
            }
            // A folder showing nothing is worth more than one showing an
            // estimate, however long either takes to walk.
            if carried && !remembered.is_empty() {
                let Some(first) = jobs.defer(work, |job| remembered.contains_key(job.path()))
                else {
                    settle(!jobs.has_waiting());
                    continue;
                };
                work = first;
            }
        }
        let crate::size_frontier::Work {
            ticket,
            generation,
            item: job,
        } = work;
        if carried
            && remembered.contains_key(job.path())
            && rechecking.as_ref() != Some(ticket.frontier())
        {
            rechecking = Some(ticket.frontier().clone());
            carried = send(PreparedReport::Rechecking(ticket.frontier().clone()));
        }
        let session = job.session();
        let current_job = carried
            && job.generation() == generation
            && current.load(Ordering::Relaxed) == job.generation()
            && session.is_none_or(|(session, _)| !session.closed());
        if current_job {
            let already = match session {
                Some((session, row)) => session.completed(row),
                None => Ok(false),
            };
            match already {
                Ok(true) => {}
                Err(error) => {
                    if let Some((session, _)) = session {
                        session.fail(error);
                        if session.wake() {
                            carried = send(PreparedReport::Changed(session.clone()));
                        }
                    }
                }
                Ok(false) => {
                    let report = |value: Measured, carried: &mut bool| {
                        // Cancelled for a folder showing nothing: this one
                        // keeps what it shows and is walked again later.
                        if !value.done && !jobs.holds(&ticket) {
                            return false;
                        }
                        // Suppress running totals below the remembered value so folders do not
                        // appear to shrink.
                        let hidden = !value.done
                            && remembered
                                .get(&value.path)
                                .is_some_and(|bytes| value.bytes <= *bytes);
                        if let Some((session, row)) = session {
                            if !hidden {
                                let notify = match session.record_measurement(row, &value) {
                                    Ok(notify) => notify,
                                    Err(_) => session.wake(),
                                };
                                if notify {
                                    *carried = send(PreparedReport::Changed(session.clone()));
                                }
                            }
                            *carried && !session.closed() && !session.revision().failed
                        } else {
                            if !hidden {
                                *carried = send(PreparedReport::LegacyMeasured(value));
                            }
                            *carried
                        }
                    };
                    let finished = read(&job, &mut |value| report(value, &mut carried));
                    if carried
                        && session.is_none_or(|(session, _)| {
                            !session.closed() && !session.revision().failed
                        })
                        && current.load(Ordering::Relaxed) == job.generation()
                    {
                        let finished = finished.or_else(|| {
                            session.filter(|_| jobs.holds(&ticket)).map(|_| Measured {
                                path: job.path().to_path_buf(),
                                bytes: 0,
                                items: 0,
                                done: true,
                                complete: false,
                                remembered: false,
                                generation: job.generation(),
                            })
                        });
                        if let Some(finished) = finished {
                            report(finished, &mut carried);
                        }
                    }
                }
            }
        }
        // Do not acknowledge via Drop; storage, reporting, and cancel handling must precede lease
        // settlement.
        if let Ok(Some(crate::size_frontier::Drained(token))) = jobs.finish(ticket) {
            if carried {
                carried = send(PreparedReport::Drained(token));
            }
        }
        // Written down only after the window has its answer. Nothing waiting
        // means nothing else is coming to wait for, whether the page ended,
        // the window moved on, or it closed.
        settle(!carried || !jobs.has_waiting());
        if !carried {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{measure, measure_with_clock, Measured, MAX_DEPTH, PROGRESS, REMEMBERED_ITEMS};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    struct Scratch {
        path: PathBuf,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.path);
        }
    }

    fn empty(name: &str) -> Scratch {
        let path = crate::test_scratch_directory("sizes", name);
        fs::create_dir_all(&path).expect("a scratch folder");
        Scratch { path }
    }

    fn tree(name: &str) -> Scratch {
        let path = crate::test_scratch_directory("sizes", name);
        std::fs::create_dir_all(path.join("inner/deeper")).expect("a scratch tree");
        seeddesk_atomic_file::write(path.join("one.bin"), vec![0_u8; 1000]).expect("a file");
        seeddesk_atomic_file::write(path.join("inner/two.bin"), vec![0_u8; 2000]).expect("a file");
        seeddesk_atomic_file::write(path.join("inner/deeper/three.bin"), vec![0_u8; 3000])
            .expect("a file");
        Scratch { path }
    }

    #[test]
    fn a_directory_is_everything_below_it_added_up() {
        let scratch = tree("total");
        let generation = AtomicU64::new(7);
        let measured = measure(&scratch.path, 7, &generation, &mut |_| true).expect("a total");
        assert_eq!(measured.bytes, 6000);
        assert_eq!(measured.items, 5, "three files and two directories");
        assert!(measured.done && measured.complete);
        assert_eq!(measured.generation, 7);
    }

    #[test]
    fn a_link_is_counted_as_itself_rather_than_walked_into() {
        let scratch = tree("links");
        // A link back to the directory it is in is a loop for anything that
        // follows links, and this must not be one.
        std::os::unix::fs::symlink(&scratch.path, scratch.path.join("inner/loop")).expect("a link");
        let generation = AtomicU64::new(1);
        let measured = measure(&scratch.path, 1, &generation, &mut |_| true).expect("a total");
        assert!(
            measured.bytes < 6000 + 4096,
            "the link added its own small size and nothing else: {}",
            measured.bytes
        );
        assert!(measured.complete);
    }

    #[test]
    fn a_file_with_several_names_is_counted_once() {
        let scratch = empty("hard-links");
        let write = |name: &str, bytes: usize| {
            let path = scratch.path.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(path, vec![b'x'; bytes]).unwrap();
        };
        write("one/big", 4000);
        write("one/own", 10);
        fs::hard_link(scratch.path.join("one/big"), scratch.path.join("one/again")).unwrap();
        fs::create_dir(scratch.path.join("two")).unwrap();
        fs::hard_link(scratch.path.join("one/big"), scratch.path.join("two/big")).unwrap();
        let total = |path: &Path| {
            let measured =
                measure(path, 1, &AtomicU64::new(1), &mut |_| true).expect("a measurement");
            (measured.bytes, measured.items)
        };
        assert_eq!(
            total(&scratch.path),
            (4010, 6),
            "every name is still an item"
        );
        assert_eq!(total(&scratch.path.join("one")), (4010, 3));
        assert_eq!(total(&scratch.path.join("two")), (4000, 1));
    }

    /// What a folder is remembered to hold is what it holds by itself, not
    /// what it added to the walk that came by.
    #[test]
    fn a_folder_sharing_files_with_one_walked_before_is_not_remembered_too_small() {
        let scratch = empty("hard-links-remembered");
        for folder in ["one", "two"] {
            fs::create_dir_all(scratch.path.join(folder).join("inner")).unwrap();
            for index in 0..REMEMBERED_ITEMS {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(scratch.path.join(format!("{folder}/inner/{index}")))
                    .unwrap();
            }
        }
        let shared = scratch.path.join("one/inner/shared");
        seeddesk_atomic_file::write(&shared, [b'x'; 100]).unwrap();
        // Both names in one folder take nothing from what it holds.
        fs::hard_link(&shared, scratch.path.join("one/inner/twice")).unwrap();
        fs::hard_link(&shared, scratch.path.join("two/inner/shared")).unwrap();
        let mut learned = Vec::new();
        measure_with_clock(
            &scratch.path,
            1,
            &AtomicU64::new(1),
            &mut |_| true,
            &mut Instant::now,
            &mut |found| learned.push((found.path, found.bytes)),
        )
        .expect("a measurement");
        // Which folder the walk meets first is the filesystem's choice.
        let names: Vec<_> = learned.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(learned.len(), 2, "{names:?}");
        let first = names[1].clone();
        assert_eq!(names[0], first.join("inner"));
        assert!(learned.iter().all(|(_, bytes)| *bytes == 100));
    }

    #[test]
    fn a_file_states_its_own_size_without_a_walk() {
        let scratch = tree("plain-file");
        let generation = AtomicU64::new(0);
        let measured =
            measure(&scratch.path.join("one.bin"), 0, &generation, &mut |_| true).expect("a size");
        assert_eq!(measured.bytes, 1000);
        assert!(measured.done && measured.complete);
    }

    #[test]
    fn a_measurement_of_somewhere_the_window_has_left_is_abandoned() {
        let scratch = tree("stale");
        let generation = AtomicU64::new(2);
        assert!(
            measure(&scratch.path, 1, &generation, &mut |_| true).is_none(),
            "a walk for an older reading of the window answers nothing"
        );
    }

    #[test]
    fn a_folder_without_folders_is_abandoned_like_any_other() {
        let scratch = tree("stale-flat");
        let generation = AtomicU64::new(2);
        assert!(measure(
            &scratch.path.join("inner/deeper"),
            1,
            &generation,
            &mut |_| true
        )
        .is_none());
    }

    #[test]
    fn something_that_cannot_be_read_is_left_out_and_said_to_be() {
        let scratch = tree("unreadable");
        let shut = scratch.path.join("inner/deeper");
        let restricted = crate::test_support::Permissions::set(&shut, 0o000);
        let generation = AtomicU64::new(0);
        let measured = measure(&scratch.path, 0, &generation, &mut |_| true).expect("a total");
        drop(restricted);
        // Root or CAP_DAC_OVERRIDE can read chmod-000 test dirs, making the walk complete.
        if !measured.complete {
            assert_eq!(measured.bytes, 3000, "what could be read is still counted");
        }
        assert!(measured.done);
    }

    #[test]
    fn nothing_is_measured_deeper_than_a_tree_is_walked() {
        let scratch = tree("deep");
        let mut path = scratch.path.join("chain");
        for _ in 0..=MAX_DEPTH {
            std::fs::create_dir_all(&path).expect("a deep chain");
            path = path.join("down");
        }
        let generation = AtomicU64::new(0);
        let measured = measure(&scratch.path, 0, &generation, &mut |_| true).expect("a total");
        assert!(!measured.complete, "the bottom was never reached");
        assert_eq!(measured.bytes, 6000);
    }

    #[test]
    fn a_slow_walk_says_how_far_it_has_got_and_a_fast_one_only_finishes() {
        for delay in [
            std::time::Duration::ZERO,
            PROGRESS,
            std::time::Duration::from_secs(60),
        ] {
            let scratch = tree("progress");
            let generation = AtomicU64::new(4);
            let mut reported: Vec<Measured> = Vec::new();
            let mut now = std::time::Instant::now();
            let finished = measure_with_clock(
                &scratch.path,
                4,
                &generation,
                &mut |measured| {
                    reported.push(measured);
                    true
                },
                &mut || {
                    now += delay;
                    now
                },
                &mut |_| {},
            )
            .expect("the final answer");
            assert!(finished.done && finished.complete);
            assert_eq!(finished.bytes, 6000);
            assert!(
                reported.iter().all(|item| !item.done),
                "progress never claims to be the final answer"
            );
            reported.push(finished);
            assert!(reported
                .windows(2)
                .all(|pair| pair[0].bytes <= pair[1].bytes && pair[0].items <= pair[1].items));
            assert_eq!(
                reported.len() > 1,
                !delay.is_zero(),
                "slow scans emit progress; fast scans need none"
            );
        }
    }

    #[test]
    fn every_folder_below_holding_enough_is_reported_with_its_own_total() {
        let scratch = tree("found");
        let big = scratch.path.join("inner/big");
        std::fs::create_dir_all(big.join("nested")).expect("a big folder");
        for index in 0..REMEMBERED_ITEMS {
            seeddesk_atomic_file::write(big.join(format!("{index}")), [0_u8; 2]).expect("a file");
        }
        let generation = AtomicU64::new(0);
        let mut found = Vec::new();
        let measured = measure_with_clock(
            &scratch.path,
            0,
            &generation,
            &mut |_| true,
            &mut std::time::Instant::now,
            &mut |learned| found.push(learned),
        )
        .expect("a total");
        assert_eq!(measured.bytes, 6000 + 2 * REMEMBERED_ITEMS);
        let inner_items = 4 + REMEMBERED_ITEMS + 1;
        assert_eq!(
            found
                .iter()
                .map(|learned| (learned.path.clone(), learned.bytes, learned.items))
                .collect::<Vec<_>>(),
            vec![
                (big, 2 * REMEMBERED_ITEMS, REMEMBERED_ITEMS + 1),
                (
                    scratch.path.join("inner"),
                    5000 + 2 * REMEMBERED_ITEMS,
                    inner_items
                ),
            ],
            "each folder as it finishes, the one asked about and small ones left out"
        );
        assert_eq!(
            measured.items,
            inner_items + 2,
            "one.bin, inner and all inside it"
        );
    }
}

#[cfg(test)]
mod prepared_tests {
    use super::*;
    use crate::{
        listing_model::FactsSession,
        size_frontier::{Frontier, Offer},
    };
    #[test]
    fn a_closed_source_stops_progress_even_if_the_host_generation_is_unchanged() {
        let session = FactsSession::new(1);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(1).unwrap());
        jobs.advance(4);
        let prepared = PreparedJob {
            path: "/fixture/prepared".into(),
            generation: 4,
            row: 0,
            session: session.clone(),
        };
        assert!(matches!(
            jobs.offer(4, vec![WorkJob::Prepared(prepared)]),
            Offer::Accepted(_)
        ));
        run_prepared_with(
            &jobs,
            &AtomicU64::new(4),
            &|report| {
                if matches!(report, PreparedReport::Drained(_)) {
                    jobs.close();
                }
                true
            },
            &mut |paths| vec![None; paths.len()],
            &mut |job, progress| {
                session.close();
                assert!(!progress(Measured {
                    path: job.path().to_path_buf(),
                    bytes: 12,
                    items: 2,
                    done: false,
                    complete: false,
                    remembered: false,
                    generation: 4
                }));
                None
            },
            &mut |_| {},
        );
        assert!(session.closed());
        assert_eq!(session.accepted_measurements(), 0);
        drop((jobs, session));
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn one_size_worker_settles_mixed_legacy_and_prepared_jobs_in_order() {
        let session = FactsSession::new(2);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(2).unwrap());
        jobs.advance(4);
        let legacy = Job {
            path: "/fixture/legacy".into(),
            generation: 4,
        };
        let prepared = PreparedJob {
            path: "/fixture/prepared".into(),
            generation: 4,
            row: 1,
            session: session.clone(),
        };
        let Offer::Accepted(token) = jobs.offer(
            4,
            vec![WorkJob::Legacy(legacy.clone()), WorkJob::Prepared(prepared)],
        ) else {
            panic!("accepted");
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let legacy_reports = std::cell::Cell::new(0);
        run_prepared_with(
            &jobs,
            &AtomicU64::new(4),
            &|report| {
                match report {
                    PreparedReport::LegacyMeasured(value) => {
                        assert_eq!(value.path, legacy.path);
                        legacy_reports.set(legacy_reports.get() + 1);
                    }
                    PreparedReport::Drained(ref returned) => {
                        assert_eq!(returned, &token);
                        assert!(session.completed(1).unwrap());
                        jobs.close();
                    }
                    _ => {}
                }
                true
            },
            &mut |paths| vec![None; paths.len()],
            &mut |job, _| {
                seen.borrow_mut().push(job.path().to_path_buf());
                Some(Measured {
                    path: job.path().to_path_buf(),
                    bytes: 12,
                    items: 2,
                    done: true,
                    complete: true,
                    remembered: false,
                    generation: 4,
                })
            },
            &mut |_| {},
        );
        assert_eq!(legacy_reports.get(), 1);
        assert_eq!(
            *seen.borrow(),
            vec![
                PathBuf::from("/fixture/legacy"),
                PathBuf::from("/fixture/prepared")
            ]
        );
        assert_eq!(session.accepted_measurements(), 1);
        drop((jobs, session));
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn accepted_size_frontier_stores_facts_before_ack_and_skips_already_completed_ids() {
        let session = FactsSession::new(3);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(3).unwrap());
        jobs.advance(7);
        let job = PreparedJob {
            path: "/fixture/a".into(),
            generation: 7,
            row: 1,
            session: session.clone(),
        };
        let Offer::Accepted(token) = jobs.offer(
            7,
            vec![
                WorkJob::Prepared(job.clone()),
                WorkJob::Prepared(job.clone()),
            ],
        ) else {
            panic!("accepted");
        };
        let reads = std::cell::Cell::new(0);
        let reports = std::cell::RefCell::new(Vec::new());
        run_prepared_with(
            &jobs,
            &AtomicU64::new(7),
            &|report| {
                if let PreparedReport::Drained(ref returned) = report {
                    assert_eq!(returned, &token);
                    assert!(session.completed(1).unwrap());
                    jobs.close();
                }
                reports.borrow_mut().push(report);
                true
            },
            &mut |paths| vec![None; paths.len()],
            &mut |job, _| {
                reads.set(reads.get() + 1);
                Some(Measured {
                    path: job.path().to_path_buf(),
                    bytes: 12,
                    items: 2,
                    done: true,
                    complete: true,
                    remembered: false,
                    generation: 7,
                })
            },
            &mut |_| {},
        );
        assert_eq!(
            reads.get(),
            1,
            "second accepted duplicate is settled without another walk"
        );
        assert_eq!(session.accepted_measurements(), 1);
        assert!(matches!(
            reports.borrow().last(),
            Some(PreparedReport::Stopped)
        ));
        drop((job, session, jobs));
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn a_page_shows_what_is_remembered_before_its_first_walk_and_hides_a_smaller_running_total() {
        let jobs = Frontier::new(std::num::NonZeroUsize::new(2).unwrap());
        jobs.advance(5);
        let first = Job {
            path: "/fixture/first".into(),
            generation: 5,
        };
        let second = Job {
            path: "/fixture/second".into(),
            generation: 5,
        };
        let Offer::Accepted(_) = jobs.offer(
            5,
            vec![
                WorkJob::Legacy(first.clone()),
                WorkJob::Legacy(second.clone()),
            ],
        ) else {
            panic!("accepted");
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let value = |path: &PathBuf, bytes: u64, done: bool, remembered: bool| Measured {
            path: path.clone(),
            bytes,
            items: 1_000,
            done,
            complete: done,
            remembered,
            generation: 5,
        };
        run_prepared_with(
            &jobs,
            &AtomicU64::new(5),
            &|report| {
                match report {
                    PreparedReport::LegacyMeasured(value) => seen.borrow_mut().push(value),
                    PreparedReport::Drained(_) => jobs.close(),
                    _ => {}
                }
                true
            },
            &mut |paths| {
                assert_eq!(paths, [first.path.clone(), second.path.clone()]);
                vec![
                    Some(Remembered {
                        bytes: 100,
                        items: 1_000,
                    }),
                    Some(Remembered {
                        bytes: 100,
                        items: 1_000,
                    }),
                ]
            },
            &mut |job, progress| {
                if job.path() == first.path {
                    assert_eq!(
                        seen.borrow().len(),
                        2,
                        "both remembered totals are shown before the first walk"
                    );
                    assert!(progress(value(&first.path, 50, false, false)));
                    assert!(progress(value(&first.path, 150, false, false)));
                    Some(value(&first.path, 120, true, false))
                } else {
                    Some(value(&second.path, 90, true, false))
                }
            },
            &mut |_| {},
        );
        assert_eq!(
            *seen.borrow(),
            vec![
                value(&first.path, 100, false, true),
                value(&second.path, 100, false, true),
                value(&first.path, 150, false, false),
                value(&first.path, 120, true, false),
                value(&second.path, 90, true, false),
            ],
            "a running total below the remembered one is never shown; a final one always is"
        );
        drop(jobs);
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn a_remembered_total_leaves_its_row_to_be_walked() {
        let session = FactsSession::new(1);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(1).unwrap());
        jobs.advance(2);
        let prepared = PreparedJob {
            path: "/fixture/remembered".into(),
            generation: 2,
            row: 0,
            session: session.clone(),
        };
        let Offer::Accepted(_) = jobs.offer(2, vec![WorkJob::Prepared(prepared)]) else {
            panic!("accepted");
        };
        run_prepared_with(
            &jobs,
            &AtomicU64::new(2),
            &|report| {
                if matches!(report, PreparedReport::Drained(_)) {
                    jobs.close();
                }
                true
            },
            &mut |paths| {
                vec![
                    Some(Remembered {
                        bytes: 7,
                        items: 1_000,
                    });
                    paths.len()
                ]
            },
            &mut |job, _| {
                assert!(
                    !session.completed(0).unwrap(),
                    "a remembered total does not finish the row"
                );
                Some(Measured {
                    path: job.path().to_path_buf(),
                    bytes: 8,
                    items: 1_001,
                    done: true,
                    complete: true,
                    remembered: false,
                    generation: 2,
                })
            },
            &mut |_| {},
        );
        assert!(session.completed(0).unwrap());
        assert_eq!(session.accepted_measurements(), 2);
        drop((jobs, session));
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn what_was_learned_is_settled_after_every_walk_and_idle_after_the_last() {
        let jobs = Frontier::new(std::num::NonZeroUsize::new(2).unwrap());
        jobs.advance(1);
        let job = |path: &str| {
            WorkJob::Legacy(Job {
                path: path.into(),
                generation: 1,
            })
        };
        let Offer::Accepted(_) = jobs.offer(1, vec![job("/fixture/a"), job("/fixture/b")]) else {
            panic!("accepted");
        };
        let settled = std::cell::RefCell::new(Vec::new());
        run_prepared_with(
            &jobs,
            &AtomicU64::new(1),
            &|report| {
                if matches!(report, PreparedReport::Drained(_)) {
                    jobs.close();
                }
                true
            },
            &mut |paths| vec![None; paths.len()],
            &mut |_, _| None,
            &mut |idle| settled.borrow_mut().push(idle),
        );
        assert_eq!(*settled.borrow(), vec![false, true]);
    }

    fn rows(session: &FactsSession, rows: std::ops::Range<u64>) -> Vec<WorkJob> {
        rows.map(|row| {
            WorkJob::Prepared(PreparedJob {
                path: format!("/fixture/{row}").into(),
                generation: 3,
                row,
                session: session.clone(),
            })
        })
        .collect()
    }

    fn known(bytes: u64) -> Option<Remembered> {
        Some(Remembered {
            bytes,
            items: 1_000,
        })
    }

    fn total(job: &WorkJob, bytes: u64, done: bool) -> Measured {
        Measured {
            path: job.path().to_path_buf(),
            bytes,
            items: 1_000,
            done,
            complete: done,
            remembered: false,
            generation: 3,
        }
    }

    #[test]
    fn folders_showing_nothing_are_walked_before_remembered_ones_are_checked_again() {
        let session = FactsSession::new(4);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(4).unwrap());
        jobs.advance(3);
        let Offer::Accepted(token) = jobs.offer(3, rows(&session, 0..4)) else {
            panic!("accepted");
        };
        let seen = std::cell::RefCell::new(Vec::new());
        run_prepared_with(
            &jobs,
            &AtomicU64::new(3),
            &|report| {
                match report {
                    PreparedReport::Rechecking(held) => {
                        assert_eq!(held, token);
                        seen.borrow_mut().push("rechecking".to_owned());
                    }
                    PreparedReport::Drained(_) => jobs.close(),
                    _ => {}
                }
                true
            },
            &mut |_| vec![known(100), None, known(100), None],
            &mut |job, _| {
                seen.borrow_mut().push(job.path().display().to_string());
                Some(total(job, 12, true))
            },
            &mut |_| {},
        );
        assert_eq!(
            *seen.borrow(),
            [
                "/fixture/1",
                "/fixture/3",
                "rechecking",
                "/fixture/0",
                "/fixture/2"
            ]
        );
        drop((jobs, session));
        crate::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn a_cancelled_recheck_stops_without_an_answer_and_is_walked_again_later() {
        let session = FactsSession::new(2);
        let jobs = Frontier::new(std::num::NonZeroUsize::new(2).unwrap());
        jobs.advance(3);
        let Offer::Accepted(first) = jobs.offer(3, rows(&session, 0..1)) else {
            panic!("accepted");
        };
        let walked = std::cell::RefCell::new(Vec::new());
        let settled = std::cell::RefCell::new(Vec::new());
        run_prepared_with(
            &jobs,
            &AtomicU64::new(3),
            &|report| {
                if matches!(report, PreparedReport::Drained(_)) {
                    jobs.close();
                }
                true
            },
            &mut |paths| {
                paths
                    .iter()
                    .map(|path| known(100).filter(|_| path.ends_with("0")))
                    .collect()
            },
            &mut |job, progress| {
                walked.borrow_mut().push(job.path().to_path_buf());
                if walked.borrow().len() == 1 {
                    assert!(progress(total(job, 50, false)));
                    // A folder showing nothing is scrolled into view.
                    jobs.cancel(&first);
                    assert!(matches!(
                        jobs.offer(3, rows(&session, 0..2)),
                        Offer::Accepted(_)
                    ));
                    assert!(!progress(total(job, 150, false)));
                    return None;
                }
                assert!(
                    !session.completed(0).unwrap(),
                    "the interrupted recheck answered nothing"
                );
                Some(total(job, 12, true))
            },
            &mut |idle| settled.borrow_mut().push(idle),
        );
        assert_eq!(
            *walked.borrow(),
            ["/fixture/0", "/fixture/1", "/fixture/0"].map(PathBuf::from)
        );
        assert_eq!(*settled.borrow(), [false, false, true]);
        assert!(session.completed(0).unwrap() && session.completed(1).unwrap());
        drop((jobs, session));
        crate::owned_work::finish_retirements_for_test();
    }
}
