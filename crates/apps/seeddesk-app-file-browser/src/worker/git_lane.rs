//! The lane that asks Git about the folder the window shows, and asks again
//! whenever the repository says its answer changed.
//!
//! One question stands at a time: a window shows one folder, so only the
//! newest question matters, and a question about another folder stops a Git
//! still busy with the last one at once. Asked again about the same folder,
//! the lane lets Git finish first: a file rewritten every second must not
//! keep Git from ever answering. The lane answers twice: first with what the
//! disk says straight away (the repository and its branch), then with what
//! Git says changed.
//!
//! Between questions the lane follows the repository's own directory — its
//! `HEAD`, its index, a merge or a rebase coming and going — and the refs of
//! the branch and its upstream, so a commit, a checkout, a `git add` or a
//! fetch made in a terminal is shown without anybody looking again. One such
//! command changes several of them, and a rebase does so for seconds, so Git is
//! asked again once they come to rest ([`Settle`]). A change
//! to a file in the work tree is not announced here: the window follows the
//! folder it shows and asks again itself.

use std::ffi::OsStr;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::Event;
use crate::git;
use crate::settle::Settle;
use crate::wait::{self, Interest};
use crate::watch::{Change, Watched, Watcher, What};

/// One question: which folder, under which of the window's requests. No
/// folder asks for nothing, and stops following the last one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Query {
    pub request: u64,
    pub path: Option<PathBuf>,
}

#[derive(Default)]
struct Waiting {
    newest: Option<Query>,
    /// The folder Git is being asked about now.
    asking: Option<PathBuf>,
    closed: bool,
}

pub(super) struct Lane {
    waiting: Mutex<Waiting>,
    /// A question waits, or the lane is closed.
    wake: wait::Wake,
    /// What Git is being asked now is nobody's question any more.
    stop: wait::Wake,
    /// The clock bursts of changes are measured on.
    now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl Lane {
    fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> std::io::Result<Self> {
        Ok(Self {
            now: Box::new(now),
            waiting: Mutex::new(Waiting::default()),
            wake: wait::Wake::new()?,
            stop: wait::Wake::new()?,
        })
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leave `query` for the lane in place of any it has not taken yet.
    pub(super) fn ask(&self, query: Query) {
        let mut waiting = self.waiting();
        if waiting.asking.is_some() && waiting.asking != query.path {
            let _ = self.stop.wake();
        }
        waiting.newest = Some(query);
        let _ = self.wake.wake();
    }

    pub(super) fn close(&self) {
        self.waiting().closed = true;
        let _ = self.stop.wake();
        let _ = self.wake.wake();
    }

    /// The newest question, if one came, or `Err` once the lane is closed.
    fn take(&self) -> Result<Option<Query>, ()> {
        let _ = self.wake.clear();
        let mut waiting = self.waiting();
        if waiting.closed {
            return Err(());
        }
        Ok(waiting.newest.take())
    }

    /// Git is about to be asked about `path`. `false` when a question about
    /// another folder came first, or the lane is closed.
    fn begin(&self, path: &Path) -> bool {
        let mut waiting = self.waiting();
        let _ = self.stop.clear();
        if waiting.closed
            || waiting
                .newest
                .as_ref()
                .is_some_and(|query| query.path.as_deref() != Some(path))
        {
            return false;
        }
        waiting.asking = Some(path.to_owned());
        true
    }

    fn end(&self) {
        self.waiting().asking = None;
    }
}

pub(super) struct CloseOnDrop(pub Arc<Lane>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Start the lane on a thread of its own. `None` when no thread or wake
/// could be made: the window then says nothing about Git.
pub(super) fn spawn(send: Arc<dyn Fn(Event) -> bool + Send + Sync>) -> Option<Arc<Lane>> {
    spawn_on(Instant::now, send)
}

fn spawn_on(
    now: impl Fn() -> Instant + Send + Sync + 'static,
    send: Arc<dyn Fn(Event) -> bool + Send + Sync>,
) -> Option<Arc<Lane>> {
    let lane = Arc::new(Lane::new(now).ok()?);
    let working = Arc::clone(&lane);
    std::thread::Builder::new()
        .name("file-explorer-git".into())
        .spawn(move || run(&working, &*send))
        .ok()?;
    Some(lane)
}

struct Asked {
    request: u64,
    path: PathBuf,
    followed: Vec<Watched>,
}

fn run(lane: &Lane, send: &dyn Fn(Event) -> bool) {
    // Made for the first repository, so a window that meets none holds none.
    // Without one the lane still answers each question; it only cannot hear
    // the repository change between them.
    let mut watcher: Option<Watcher> = None;
    let mut asked: Option<Asked> = None;
    let mut settle = Settle::default();
    loop {
        let mut descriptors = vec![(lane.wake.as_fd(), Interest::Readable)];
        if let Some(watcher) = &watcher {
            descriptors.push((watcher.as_fd(), Interest::Readable));
        }
        let settled = || match settle.wait((lane.now)()) {
            None => Some(Duration::MAX),
            Some(left) => (!left.is_zero()).then_some(left),
        };
        if wait::first_ready(&descriptors, &settled).is_err() {
            return;
        }
        let Ok(newest) = lane.take() else {
            return;
        };
        let changed = match watcher.as_ref().map(Watcher::changes) {
            Some(Ok(changes)) => changes.iter().any(changes_the_answer),
            Some(Err(_)) => {
                watcher = None;
                false
            }
            None => false,
        };
        if changed {
            settle.changed((lane.now)());
        }
        let question = match newest {
            Some(query) => {
                // Its answer is read after every change heard so far.
                settle.clear();
                forget(watcher.as_ref(), asked.take());
                query
            }
            None if settle.take_due((lane.now)()) => {
                let Some(old) = asked.take() else {
                    continue;
                };
                let query = Query {
                    request: old.request,
                    path: Some(old.path.clone()),
                };
                forget(watcher.as_ref(), Some(old));
                query
            }
            None => continue,
        };
        let Some(path) = question.path else {
            continue;
        };
        match answer(lane, &mut watcher, question.request, path, send) {
            Ok(following) => asked = following,
            Err(Gone) => return,
        }
    }
}

/// Whether a change to the repository's directory can change Git's answer.
/// Git makes a lock beside each file it is about to replace; the replacement
/// is the change, not the lock.
fn changes_the_answer(change: &Change) -> bool {
    let lock = |name: &OsStr| name.as_bytes().ends_with(b".lock");
    match &change.what {
        What::Added(name) | What::Changed(name) | What::Removed(name) => !lock(name),
        _ => true,
    }
}

struct Gone;

/// Answer `request` about `path`: what the disk says at once, then Git's
/// answer. What is followed for it afterwards, if it is in a repository.
fn answer(
    lane: &Lane,
    watcher: &mut Option<Watcher>,
    request: u64,
    path: PathBuf,
    send: &dyn Fn(Event) -> bool,
) -> Result<Option<Asked>, Gone> {
    let say = |reading: Option<git::Reading>| {
        send(Event::Git {
            request,
            path: path.clone(),
            reading: reading.map(Box::new),
        })
        .then_some(())
        .ok_or(Gone)
    };
    let Some((repository, mut reading)) = git::found(&path) else {
        say(None)?;
        return Ok(None);
    };
    say(Some(reading.clone()))?;
    if watcher.is_none() {
        *watcher = Watcher::new().ok();
    }
    // Watch before querying Git so changes made during the query are not lost.
    let mut followed = follow(watcher.as_ref(), git::followed(&repository, &reading));
    // A repository using an extension no reading handles is asked nothing;
    // its directories stay followed, so a changed configuration is read
    // again.
    if reading.unknown_extension.is_some() {
        return Ok(Some(Asked {
            request,
            path,
            followed,
        }));
    }
    let stopped = |followed| {
        forget(
            watcher.as_ref(),
            Some(Asked {
                request,
                path: path.clone(),
                followed,
            }),
        );
        Ok(None)
    };
    if !lane.begin(&path) {
        return stopped(followed);
    }
    let status = git::read_status(&repository, &path, lane.stop.as_fd());
    lane.end();
    match status {
        Err(git::Unread::Superseded) => return stopped(followed),
        Err(git::Unread::TooLarge | git::Unread::Failed) => reading.unread = true,
        Ok(status) => {
            if let (git::Head::Unknown, Some(branch)) = (&reading.head, &status.branch) {
                reading.head = git::Head::Branch(branch.clone());
            }
            reading.status = Some(status);
        }
    }
    if let Some(upstream) = git::followed_upstream(&repository, &reading) {
        followed.extend(follow(watcher.as_ref(), vec![(upstream, false)]));
    }
    say(Some(reading))?;
    Ok(Some(Asked {
        request,
        path,
        followed,
    }))
}

/// Follow each path, a directory or else a file. One that cannot be followed
/// is only not heard about.
fn follow(watcher: Option<&Watcher>, paths: Vec<(PathBuf, bool)>) -> Vec<Watched> {
    let Some(watcher) = watcher else {
        return Vec::new();
    };
    paths
        .into_iter()
        .filter_map(|(path, directory)| {
            if directory {
                watcher.directory(path).ok()
            } else {
                watcher.file(path).ok()
            }
        })
        .collect()
}

fn forget(watcher: Option<&Watcher>, asked: Option<Asked>) {
    if let (Some(watcher), Some(asked)) = (watcher, asked) {
        for watched in asked.followed {
            watcher.forget(watched);
        }
    }
}

#[cfg(test)]
#[path = "git_lane_tests.rs"]
mod tests;
