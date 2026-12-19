//! The streaming search lane is independent of file and network mutations.
use crate::file_search::{self, Coverage, Options, Problem, Walk};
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
    /// Tighten the active search query without restarting the walk from disk.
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

fn apply_refine(
    walk: &mut Walk,
    query: Query,
    include_contents: bool,
    content_only: &mut Vec<PathBuf>,
    cancelled: &impl Fn() -> bool,
) -> Vec<PathBuf> {
    walk.refine(query.clone());
    if !include_contents || content_only.is_empty() {
        return Vec::new();
    }
    let mut kept = Vec::with_capacity(content_only.len());
    let mut pruned = Vec::new();
    for path in content_only.drain(..) {
        if cancelled() {
            break;
        }
        let name_matches = path
            .file_name()
            .is_some_and(|n| query.matches(&n.to_string_lossy()));
        if name_matches {
            // Now a filename match: stays in results, no longer content-only.
            continue;
        }
        if walk.still_matches_contents(&path) {
            kept.push(path);
        } else {
            pruned.push(path);
        }
    }
    *content_only = kept;
    pruned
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
                let mut walk = match file_search::start(root, options) {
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
                let mut content_only: Vec<PathBuf> = Vec::new();
                let mut first = true;
                while work.current(generation) {
                    if let Some(query) = work.take_refine(generation) {
                        let pruned = apply_refine(
                            &mut walk,
                            query,
                            include_contents,
                            &mut content_only,
                            &|| !work.current(generation),
                        );
                        if !pruned.is_empty()
                            && work.current(generation)
                            && !send(Event::SearchBatch {
                                generation,
                                entries: Vec::new(),
                                pruned,
                                coverage: walk.coverage().clone(),
                                complete: false,
                                first: false,
                            })
                        {
                            return;
                        }
                    }
                    let Some(mut batch) = walk.step(&mut || !work.current(generation)) else {
                        break;
                    };
                    if include_contents && !batch.content_only.is_empty() {
                        content_only.extend(batch.content_only);
                    }
                    let mut pruned = Vec::new();
                    if let Some(query) = work.take_refine(generation) {
                        batch.entries.retain(|entry| {
                            query.matches(&entry.name)
                                || (include_contents && walk.still_matches_contents(&entry.path))
                        });
                        pruned = apply_refine(
                            &mut walk,
                            query,
                            include_contents,
                            &mut content_only,
                            &|| !work.current(generation),
                        );
                    }
                    if !work.current(generation) {
                        break;
                    }
                    let complete = batch.complete;
                    let coverage: Coverage = batch.coverage;
                    if !send(Event::SearchBatch {
                        generation,
                        entries: batch.entries,
                        pruned,
                        coverage,
                        complete,
                        first,
                    }) {
                        return;
                    }
                    first = false;
                    if complete {
                        break;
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
