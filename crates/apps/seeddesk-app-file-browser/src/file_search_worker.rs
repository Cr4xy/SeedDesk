//! The streaming search lane is independent of file and network mutations.
use crate::file_search::{self, Coverage, Options, Problem};
use crate::files::{Entry, Kind};
use crate::search::Query;
use crate::worker::{Event, WorkerSource};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Condvar, Mutex,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start {
        generation: u64,
        root: PathBuf,
        options: Options,
    },
    /// Tighten the active search query without restarting the walk from disk,
    /// or narrow what a finished search inside files found.
    Refine {
        generation: u64,
        query: Query,
    },
    Cancel,
}

#[derive(Default)]
struct State {
    command: Option<Command>,
    refine: Option<(u64, Query)>,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct Lane {
    state: Mutex<State>,
    changed: Condvar,
    current: AtomicU64,
}

impl Lane {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn submit(&self, command: Command) {
        let mut state = self.lock_state();
        if state.closed {
            return;
        }
        match command {
            Command::Start { generation, .. } => {
                self.current.store(generation, Ordering::Relaxed);
                state.refine = None;
                state.command = Some(command);
            }
            Command::Cancel => {
                self.current.store(0, Ordering::Relaxed);
                state.refine = None;
                state.command = Some(Command::Cancel);
            }
            Command::Refine { generation, query } => {
                if !self.current(generation) {
                    return;
                }
                if let Some(Command::Start {
                    generation: queued,
                    options,
                    ..
                }) = &mut state.command
                {
                    if *queued == generation {
                        options.query = query;
                        self.changed.notify_one();
                        return;
                    }
                }
                state.refine = Some((generation, query));
            }
        }
        self.changed.notify_one();
    }

    pub(crate) fn current(&self, generation: u64) -> bool {
        self.current.load(Ordering::Relaxed) == generation
    }

    fn take_refine(&self, generation: u64) -> Option<Query> {
        let mut state = self.lock_state();
        match state.refine.take() {
            Some((g, query)) if g == generation => Some(query),
            _ => None,
        }
    }

    /// Whether a still newer wording waits for the search being worked on.
    fn refining(&self, generation: u64) -> bool {
        self.lock_state()
            .refine
            .as_ref()
            .is_some_and(|(queued, _)| *queued == generation)
    }

    /// The next narrower wording for a search whose walk is over, or nothing
    /// once other work, a cancellation or the window's end replaces it.
    fn wait_refine(&self, generation: u64) -> Option<Query> {
        let mut state = self.lock_state();
        loop {
            if state.closed || state.command.is_some() || !self.current(generation) {
                return None;
            }
            if let Some((queued, query)) = state.refine.take() {
                if queued == generation {
                    return Some(query);
                }
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn close(&self) {
        self.current.store(0, Ordering::Relaxed);
        let mut state = self.lock_state();
        state.command = None;
        state.refine = None;
        state.closed = true;
        self.changed.notify_one();
    }

    fn next(&self) -> Option<Command> {
        let mut state = self.lock_state();
        loop {
            if state.closed {
                return None;
            }
            if let Some(command) = state.command.take() {
                return Some(command);
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

struct Retirement<'a>(&'a Lane, &'a crate::worker::Events);
pub(crate) struct CloseOnDrop(pub(crate) Arc<Lane>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Drop for Retirement<'_> {
    fn drop(&mut self) {
        self.0.close();
        (self.1)(Event::WorkerStopped(WorkerSource::Search));
    }
}

/// What a search inside files has shown so far, so that a narrower wording is
/// answered from these files alone.
#[derive(Default)]
struct Found(Vec<Hit>);

struct Hit {
    path: PathBuf,
    /// Only an ordinary file is ever opened for its text.
    readable: bool,
}

impl Found {
    fn add(&mut self, entries: &[Entry]) {
        self.0.extend(entries.iter().map(|entry| Hit {
            path: entry.path.clone(),
            readable: entry.kind == Kind::File && !entry.link,
        }));
    }

    /// Forget and return every file that `query`, by name or text, no longer
    /// finds. Files not reached before `interrupted` stay for the next pass.
    fn narrow(
        &mut self,
        query: &Query,
        mut text_matches: impl FnMut(&std::path::Path) -> bool,
        interrupted: &impl Fn() -> bool,
    ) -> Vec<PathBuf> {
        let mut gone = Vec::new();
        let mut stopped = false;
        self.0.retain_mut(|hit| {
            stopped = stopped || interrupted();
            let named = || {
                hit.path
                    .file_name()
                    .is_some_and(|name| query.matches(&name.to_string_lossy()))
            };
            if stopped || named() || (hit.readable && text_matches(&hit.path)) {
                return true;
            }
            gone.push(std::mem::take(&mut hit.path));
            false
        });
        gone
    }
}

/// Answer narrower wordings of a finished search inside files until something
/// else is asked of the lane. The folder is closed while nothing is asked, so
/// that a resting search never keeps a drive from being ejected.
fn narrow_finished(
    lane: &Lane,
    send: &impl Fn(Event) -> bool,
    generation: u64,
    (root, mut options): (PathBuf, Options),
    coverage: &Coverage,
    found: &mut Found,
) -> bool {
    while let Some(query) = lane.wait_refine(generation) {
        options.query = query.clone();
        let mut walk = match file_search::start(root.clone(), options.clone()) {
            Ok(walk) => walk,
            Err(reason) => {
                return !lane.current(generation)
                    || send(Event::SearchFailed { generation, reason });
            }
        };
        let pruned = found.narrow(&query, |path| walk.still_matches_contents(path), &|| {
            !lane.current(generation) || lane.refining(generation)
        });
        drop(walk);
        if !lane.current(generation) {
            break;
        }
        if !send(Event::SearchBatch {
            generation,
            entries: Vec::new(),
            pruned,
            coverage: coverage.clone(),
            complete: !lane.refining(generation),
            first: false,
        }) {
            return false;
        }
    }
    true
}

pub(crate) fn spawn(send: Arc<impl Fn(Event) -> bool + Send + Sync + 'static>) -> Arc<Lane> {
    let lane = Arc::new(Lane::default());
    let work = Arc::clone(&lane);
    let stopped_send = Arc::clone(&send);
    let started = std::thread::Builder::new()
        .name("file-explorer-search".into())
        .spawn(move || {
            let _retire = Retirement(&work, send.as_ref());
            while let Some(command) = work.next() {
                let Command::Start {
                    generation,
                    root,
                    options,
                } = command
                else {
                    continue;
                };
                if !work.current(generation) {
                    continue;
                }
                let include_contents = options.include_contents;
                let mut walk = match file_search::start(root.clone(), options.clone()) {
                    Ok(walk) => walk,
                    Err(reason) => {
                        if work.current(generation)
                            && !send(Event::SearchFailed { generation, reason })
                        {
                            break;
                        }
                        continue;
                    }
                };
                let mut found = Found::default();
                let mut first = true;
                let mut finished = None;
                while work.current(generation) {
                    let Some(mut batch) = walk.step(&mut || !work.current(generation)) else {
                        break;
                    };
                    if include_contents {
                        found.add(&batch.entries);
                    }
                    let mut pruned = Vec::new();
                    if let Some(query) = work.take_refine(generation) {
                        walk.refine(query.clone());
                        if include_contents {
                            pruned = found.narrow(
                                &query,
                                |path| walk.still_matches_contents(path),
                                &|| !work.current(generation) || work.refining(generation),
                            );
                            batch.entries.retain(|entry| !pruned.contains(&entry.path));
                        } else {
                            batch.entries.retain(|entry| query.matches(&entry.name));
                        }
                    }
                    if !work.current(generation) {
                        break;
                    }
                    let complete = batch.complete;
                    if !send(Event::SearchBatch {
                        generation,
                        entries: batch.entries,
                        pruned,
                        coverage: batch.coverage.clone(),
                        complete: complete && !(include_contents && work.refining(generation)),
                        first,
                    }) {
                        return;
                    }
                    first = false;
                    if complete {
                        finished = Some(batch.coverage);
                        break;
                    }
                }
                drop(walk);
                if let Some(coverage) = finished.filter(|_| include_contents) {
                    if !narrow_finished(
                        &work,
                        send.as_ref(),
                        generation,
                        (root, options),
                        &coverage,
                        &mut found,
                    ) {
                        return;
                    }
                }
            }
        });
    if started.is_err() {
        lane.close();
        stopped_send(Event::WorkerStopped(WorkerSource::Search));
    }
    lane
}

/// Public alias kept for worker event signatures.
pub type SearchProblem = Problem;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_query_coalesces_and_cancel_fences_refine_and_old_work() {
        let lane = Lane::default();
        for generation in [1, 2] {
            lane.submit(Command::Start {
                generation,
                root: "/".into(),
                options: Options::names(Query::new("x")),
            });
        }
        assert!(!lane.current(1));
        // Refining a queued Start updates its options in place.
        lane.submit(Command::Refine {
            generation: 2,
            query: Query::new("xy"),
        });
        assert_eq!(
            lane.next(),
            Some(Command::Start {
                generation: 2,
                root: "/".into(),
                options: Options::names(Query::new("xy")),
            })
        );
        // Refining an active walk queues only the newest refinement.
        lane.submit(Command::Refine {
            generation: 2,
            query: Query::new("xyz"),
        });
        lane.submit(Command::Refine {
            generation: 2,
            query: Query::new("xyza"),
        });
        assert_eq!(lane.take_refine(2), Some(Query::new("xyza")));

        lane.submit(Command::Cancel);
        lane.submit(Command::Refine {
            generation: 2,
            query: Query::new("stale"),
        });
        assert_eq!(lane.next(), Some(Command::Cancel));
        assert!(!lane.current(2));
        assert_eq!(lane.take_refine(2), None);
        lane.close();
        assert_eq!(lane.next(), None);
    }

    #[test]
    fn a_finished_search_inside_files_narrows_what_it_found_without_walking_again() {
        let place = crate::test_helpers::Directory::new("search-narrow");
        for (name, text) in [
            ("harbour plan.txt", "nothing of note"),
            ("harbour repair.txt", "nothing of note"),
            ("letter.txt", "the harbour needs a repair"),
            ("diary.txt", "a day at the harbour"),
        ] {
            place.write(name, text);
        }
        let (tell, told) = std::sync::mpsc::channel();
        let lane = spawn(Arc::new(move |event| tell.send(event).is_ok()));
        let options = |query: &str| Options {
            include_contents: true,
            ..Options::names(Query::new(query))
        };
        lane.submit(Command::Start {
            generation: 1,
            root: place.path.clone(),
            options: options("harbour"),
        });
        // Everything told until the search rests, as (found, pruned) names.
        let settle =
            || {
                let (mut found, mut gone) = (Vec::new(), Vec::new());
                loop {
                    match told.recv().unwrap() {
                        Event::SearchBatch {
                            entries,
                            pruned,
                            complete,
                            ..
                        } => {
                            found.extend(entries.into_iter().map(|entry| entry.name));
                            gone.extend(pruned.iter().map(|path| {
                                path.file_name().unwrap().to_str().unwrap().to_owned()
                            }));
                            if complete {
                                found.sort();
                                gone.sort();
                                return (found, gone);
                            }
                        }
                        other => panic!("{other:?}"),
                    }
                }
            };
        assert_eq!(
            settle().0,
            [
                "diary.txt",
                "harbour plan.txt",
                "harbour repair.txt",
                "letter.txt"
            ]
        );
        // A second walk would find this one.
        place.write("later harbour repair.txt", "");
        lane.submit(Command::Refine {
            generation: 1,
            query: Query::new("harbour repair"),
        });
        // The plan was found by its name alone, the diary by its text alone.
        assert_eq!(
            settle(),
            (
                Vec::new(),
                vec!["diary.txt".to_owned(), "harbour plan.txt".to_owned()]
            )
        );
        lane.submit(Command::Refine {
            generation: 1,
            query: Query::new("harbour repair needs"),
        });
        assert_eq!(
            settle(),
            (Vec::new(), vec!["harbour repair.txt".to_owned()])
        );
        // Other work takes the lane from a resting search.
        lane.submit(Command::Start {
            generation: 2,
            root: place.path.clone(),
            options: options("later"),
        });
        assert_eq!(settle().0, ["later harbour repair.txt"]);
        lane.close();
        assert!(matches!(
            told.recv().unwrap(),
            Event::WorkerStopped(WorkerSource::Search)
        ));
    }

    #[test]
    fn a_narrowing_that_is_itself_overtaken_leaves_the_rest_for_the_next() {
        let mut found = Found(
            ["a", "b", "c"]
                .map(|name| Hit {
                    path: name.into(),
                    readable: true,
                })
                .into(),
        );
        let read = std::cell::Cell::new(0);
        let gone = found.narrow(
            &Query::new("word"),
            |_| {
                read.set(read.get() + 1);
                false
            },
            &|| read.get() == 2,
        );
        assert_eq!(gone, ["a", "b"].map(PathBuf::from));
        assert_eq!(found.0.len(), 1);
        // What is not an ordinary file is never opened for its text.
        found.0[0].readable = false;
        assert_eq!(
            found.narrow(&Query::new("word"), |_| unreachable!(), &|| false),
            [PathBuf::from("c")]
        );
    }

    #[test]
    fn retirement_cancels_current_work_and_reports_the_search_route() {
        let lane = Lane::default();
        lane.submit(Command::Start {
            generation: 1,
            root: "/".into(),
            options: Options::names(Query::new("x")),
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let send = move |event| {
            captured.lock().unwrap().push(event);
            true
        };
        {
            let _retirement = Retirement(&lane, &send);
        }
        assert!(!lane.current(1));
        assert_eq!(lane.next(), None);
        assert_eq!(
            *events.lock().unwrap(),
            [Event::WorkerStopped(WorkerSource::Search)]
        );
    }

    #[test]
    fn router_retirement_closes_the_independent_lane() {
        let lane = Arc::new(Lane::default());
        lane.submit(Command::Start {
            generation: 1,
            root: "/".into(),
            options: Options::names(Query::new("x")),
        });
        drop(CloseOnDrop(Arc::clone(&lane)));
        assert!(!lane.current(1));
        assert_eq!(lane.next(), None);
    }
}
