//! Revision receipts and save lanes. Destination resolution and writing both
//! run through the shared detached operation task; polling only moves messages.

use super::save_order::{Admission, Intent, PreparedSave as Request, Publication, Service};
use crate::saved::OperationTask;
use seeddesk_atomic_file::{PinnedReplacing, ReplacementReceipt, Replacing};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveId(pub(super) u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveResult {
    Written,
    Failed(String),
    /// A newer request to the same destination replaced this queued snapshot.
    Superseded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub id: SaveId,
    pub epoch: u64,
    pub revision: u64,
}

/// Writes and publishes one snapshot at its admitted destination: `false` when
/// a newer save to the same file took its place.
pub(super) type Write = Box<dyn FnOnce(Resolved) -> Result<bool, String> + Send>;

/// A write whose staged [`Replacing`] the lane publishes.
pub(super) fn staged(
    write: impl FnOnce(&Path) -> Result<Replacing, String> + Send + 'static,
) -> Write {
    Box::new(move |resolved| {
        let stage = write(&resolved.destination)?;
        resolved.publish(stage).map_err(|error| error.to_string())
    })
}
/// A write that publishes its own pinned stage through the [`Destination`].
pub(super) fn pinned(
    write: impl FnOnce(Destination) -> Result<bool, String> + Send + 'static,
) -> Write {
    Box::new(move |resolved| write(Destination(resolved)))
}

/// Where an admitted save is written, handed to a writer that checks the file
/// standing there before it replaces it
/// ([`super::Flow::save_in_background_pinned_prepared`]).
#[derive(Debug)]
pub struct Destination(Resolved);
impl Destination {
    /// The resolved file. Create the stage with
    /// [`PinnedReplacing::create_exact`] at exactly this path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.destination
    }
    /// [`Publication::New`] for a name the person chose because nothing stood
    /// there: publishing leaves whatever appeared there meanwhile alone.
    #[must_use]
    pub fn publication(&self) -> Publication {
        self.0.publication
    }
    /// Put `stage` in place under this save's order, unless the file it was
    /// checked against changed since
    /// ([`seeddesk_atomic_file::destination_changed`]). Nothing when a newer
    /// save to the same file took this one's place.
    pub fn publish(&self, stage: PinnedReplacing) -> std::io::Result<Option<ReplacementReceipt>> {
        match &self.0.admission {
            Some((_, admission)) => admission.publish_pinned(stage, self.0.publication),
            #[cfg(any(test, feature = "test-support"))]
            None => match self.0.publication {
                Publication::Replace => stage.commit_synced(),
                Publication::New => stage.commit_new_synced(),
            }
            .map(Some),
            #[cfg(not(any(test, feature = "test-support")))]
            None => unreachable!("native resolution always has an admission"),
        }
    }
    /// [`Self::publish`] for a place that keeps no stage private to this
    /// account, such as a drive every account may write: nothing compares the
    /// file again at the moment it is replaced. `false` when a newer save to
    /// the same file took this one's place.
    pub fn publish_staged(&self, stage: Replacing) -> std::io::Result<bool> {
        self.0.publish(stage)
    }
}
#[derive(Debug)]
pub(super) struct Resolved {
    destination: PathBuf,
    admission: Option<(Intent, Admission)>,
    /// Chosen when the lane starts writing, from the job and the lane.
    publication: Publication,
}
impl Resolved {
    fn matches(&self, request: &Request) -> bool {
        match request.intent() {
            Some(intent) => self
                .admission
                .as_ref()
                .is_some_and(|(admitted, _)| *admitted == intent),
            #[cfg(any(test, feature = "test-support"))]
            None => true,
            #[cfg(not(any(test, feature = "test-support")))]
            None => unreachable!("native requests have a captured intent"),
        }
    }
    fn publish(&self, stage: Replacing) -> std::io::Result<bool> {
        match &self.admission {
            Some((_, admission)) => admission.publish_as(stage, self.publication),
            #[cfg(any(test, feature = "test-support"))]
            None => match self.publication {
                Publication::Replace => stage.commit(),
                Publication::New => stage.commit_new(),
            }
            .map(|()| true),
            #[cfg(not(any(test, feature = "test-support")))]
            None => unreachable!("native resolution always has an admission"),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    fn scripted(destination: PathBuf) -> Self {
        Self {
            destination,
            admission: None,
            publication: Publication::Replace,
        }
    }
}
struct Job {
    stamp: Stamp,
    path: PathBuf,
    write: Write,
    request: Request,
    publication: Publication,
}
pub(super) struct Finished {
    pub stamp: Stamp,
    pub path: PathBuf,
    pub result: SaveResult,
}
struct Resolving {
    task: OperationTask<Resolved>,
    job: Job,
}
struct Writing {
    task: OperationTask<bool>,
    stamp: Stamp,
    path: PathBuf,
    publication: Publication,
}
#[derive(Default)]
struct Lane {
    newest: u64,
    writing: Option<Writing>,
    queued: Option<(Job, Resolved)>,
    /// A save of this lane created the free name it was chosen for, so later
    /// saves queued behind it replace this window's own file.
    created: bool,
}

trait Executor: Send {
    fn request(&mut self) -> Result<Request, String>;
    fn retry_preparation(&self) -> bool {
        false
    }
    // A controlled executor has no external worker after its test ends.
    fn retain_on_close(&self) -> bool {
        true
    }
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _generation: u64) {
        unreachable!("only worker executors drain")
    }
    fn resolve(
        &mut self,
        path: PathBuf,
        request: Request,
    ) -> Result<OperationTask<Resolved>, String>;
    fn write(&mut self, resolved: Resolved, work: Write) -> Result<OperationTask<bool>, String>;
}
#[derive(Default)]
struct Completion {
    generation: Mutex<u64>,
    changed: Condvar,
}
impl Completion {
    fn wake(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        self.changed.notify_one();
    }
}
#[derive(Default)]
struct Workers {
    completion: Arc<Completion>,
    // An unconfigured flow is cheap to construct and drop, including in tests.
    // App startup can request Service::session before constructing its windows;
    // the first native request otherwise starts preparation and is refused.
    service: Option<Service>,
}
impl Executor for Workers {
    fn retry_preparation(&self) -> bool {
        self.service.as_ref().is_some_and(Service::retry)
    }
    fn request(&mut self) -> Result<Request, String> {
        self.service.get_or_insert_with(Service::session).prepare()
    }
    fn resolve(
        &mut self,
        path: PathBuf,
        request: Request,
    ) -> Result<OperationTask<Resolved>, String> {
        {
            let completion = self.completion.clone();
            OperationTask::start(
                move || {
                    let intent = request
                        .intent()
                        .ok_or_else(|| "Controlled saves use their test executor.".to_owned())?;
                    let admission = request.admit(&path).map_err(|error| error.to_string())?;
                    Ok(Resolved {
                        destination: admission.destination().to_owned(),
                        admission: Some((intent, admission)),
                        publication: Publication::Replace,
                    })
                },
                move || completion.wake(),
            )
        }
    }
    fn write(&mut self, resolved: Resolved, work: Write) -> Result<OperationTask<bool>, String> {
        let completion = self.completion.clone();
        OperationTask::start(move || work(resolved), move || completion.wake())
    }
    fn generation(&self) -> u64 {
        *self
            .completion
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
    fn wait(&self, before: u64) {
        let mut generation = self
            .completion
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *generation == before {
            generation = self
                .completion
                .changed
                .wait(generation)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub(super) struct Saves {
    resolving: HashMap<PathBuf, Resolving>,
    lanes: HashMap<PathBuf, Lane>,
    finished: VecDeque<Finished>,
    executor: Box<dyn Executor>,
    draining: bool,
}
impl Default for Saves {
    fn default() -> Self {
        Self::with_executor(Box::new(Workers::default()))
    }
}
struct Drain {
    state: Arc<Mutex<Option<Saves>>>,
    task: Option<crate::saved::ReadTask<()>>,
}
static DRAINS: Mutex<Vec<Drain>> = Mutex::new(Vec::new());

// Called only after the shared shell has dropped every application window.
pub(super) fn finish_drains() {
    let drains = std::mem::take(&mut *DRAINS.lock().unwrap_or_else(PoisonError::into_inner));
    for drain in drains {
        if let Some(task) = drain.task {
            let _ = task.finish();
        }
        // Failed worker admission leaves the owned lanes intact. With no
        // windows left, the exit path itself can complete that finite drain.
        let pending = drain
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(saves) = pending {
            saves.finish();
        }
    }
}
impl Drop for Saves {
    fn drop(&mut self) {
        if self.draining || !self.active() || !self.executor.retain_on_close() {
            return;
        }
        let mut pending = std::mem::take(self);
        pending.draining = true;
        let state = Arc::new(Mutex::new(Some(pending)));
        let working = state.clone();
        let task = crate::saved::ReadTask::start(move || {
            let pending = working
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(saves) = pending {
                saves.finish();
            }
            Ok(())
        })
        .ok();
        super::recovery::finish_on_exit();
        let mut drains = DRAINS.lock().unwrap_or_else(PoisonError::into_inner);
        drains.retain(|drain| drain.task.as_ref().is_none_or(|task| task.poll().is_none()));
        drains.push(Drain { state, task });
    }
}
impl Saves {
    fn with_executor(executor: Box<dyn Executor>) -> Self {
        Self {
            resolving: HashMap::new(),
            lanes: HashMap::new(),
            finished: VecDeque::new(),
            executor,
            draining: false,
        }
    }
    pub(super) fn with_service(service: Service) -> Self {
        Self::with_executor(Box::new(Workers {
            service: Some(service),
            ..Workers::default()
        }))
    }
    fn finish(mut self) {
        while self.pending() {
            let generation = self.executor.generation();
            while self.poll().is_some() {}
            if self.active() {
                // Any resolver or writer completion wakes the owner: another
                // target keeps advancing while one destination stalls.
                self.executor.wait(generation);
            }
        }
    }
    pub fn pending(&self) -> bool {
        !self.finished.is_empty() || self.active()
    }
    fn active(&self) -> bool {
        !self.resolving.is_empty()
            || self
                .lanes
                .values()
                .any(|lane| lane.writing.is_some() || lane.queued.is_some())
    }
    pub fn contains(&self, id: SaveId) -> bool {
        self.finished.iter().any(|f| f.stamp.id == id)
            || self.resolving.values().any(|r| r.job.stamp.id == id)
            || self.lanes.values().any(|lane| {
                lane.writing.as_ref().is_some_and(|w| w.stamp.id == id)
                    || lane
                        .queued
                        .as_ref()
                        .is_some_and(|(job, _)| job.stamp.id == id)
            })
    }
    pub(super) fn prepare(&mut self) -> Result<Request, String> {
        self.executor.request()
    }
    pub(super) fn retry_preparation(&self) -> bool {
        self.executor.retry_preparation()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn submit(&mut self, stamp: Stamp, path: PathBuf, write: Write) {
        let prepared = self.prepare();
        self.submit_prepared(stamp, path, write, prepared, Publication::Replace);
    }
    pub(super) fn submit_prepared(
        &mut self,
        stamp: Stamp,
        path: PathBuf,
        write: Write,
        prepared: Result<Request, String>,
        publication: Publication,
    ) {
        let request = match prepared {
            Ok(request) => request,
            Err(error) => {
                self.finished.push_back(Finished {
                    stamp,
                    path,
                    result: SaveResult::Failed(error),
                });
                return;
            }
        };
        let job = Job {
            stamp,
            path: path.clone(),
            write,
            request,
            publication,
        };
        if let Some(resolving) = self.resolving.get_mut(&path) {
            if job.stamp.id.0 < resolving.job.stamp.id.0 {
                self.finished
                    .push_back(finished(job, SaveResult::Superseded));
                return;
            }
            let old = std::mem::replace(&mut resolving.job, job);
            self.finished
                .push_back(finished(old, SaveResult::Superseded));
            return;
        }
        match self.executor.resolve(path.clone(), job.request.clone()) {
            Ok(task) => {
                self.resolving.insert(path, Resolving { task, job });
            }
            Err(error) => self
                .finished
                .push_back(finished(job, SaveResult::Failed(error))),
        }
    }
    pub fn poll(&mut self) -> Option<Finished> {
        // Reap writer commits before resolvers so a late alias cannot overwrite the lane watermark.
        for lane in self.lanes.values_mut() {
            if let Some(result) = lane.writing.as_ref().and_then(|w| w.task.poll()) {
                let writing = lane.writing.take().expect("completed writer");
                lane.created |= writing.publication == Publication::New && result == Ok(true);
                self.finished.push_back(Finished {
                    stamp: writing.stamp,
                    path: writing.path,
                    result: result.map_or_else(SaveResult::Failed, |published| {
                        if published {
                            SaveResult::Written
                        } else {
                            SaveResult::Superseded
                        }
                    }),
                });
            }
        }
        let resolutions: Vec<_> = self
            .resolving
            .iter()
            .filter_map(|(path, r)| r.task.poll().map(|result| (path.clone(), result)))
            .collect();
        for (path, result) in resolutions {
            let job = self
                .resolving
                .remove(&path)
                .expect("completed resolution")
                .job;
            match result {
                Err(error) => self
                    .finished
                    .push_back(finished(job, SaveResult::Failed(error))),
                Ok(resolved) => {
                    if !resolved.matches(&job.request) {
                        // A newer request coalesced while this resolver was
                        // admitting the older intent. Admit the retained newest
                        // snapshot before it may stage; never reuse an old ticket.
                        match self.executor.resolve(job.path.clone(), job.request.clone()) {
                            Ok(task) => {
                                self.resolving.insert(path, Resolving { task, job });
                            }
                            Err(error) => self
                                .finished
                                .push_back(finished(job, SaveResult::Failed(error))),
                        }
                        continue;
                    }
                    let lane = self.lanes.entry(resolved.destination.clone()).or_default();
                    if job.stamp.id.0 < lane.newest {
                        self.finished
                            .push_back(finished(job, SaveResult::Superseded));
                    } else {
                        lane.newest = job.stamp.id.0;
                        if let Some((old, _)) = lane.queued.replace((job, resolved)) {
                            self.finished
                                .push_back(finished(old, SaveResult::Superseded));
                        }
                    }
                }
            }
        }
        for lane in self.lanes.values_mut() {
            if lane.writing.is_some() {
                continue;
            }
            if let Some((job, mut resolved)) = lane.queued.take() {
                let Job {
                    stamp,
                    path,
                    write,
                    publication,
                    ..
                } = job;
                resolved.publication = if lane.created {
                    Publication::Replace
                } else {
                    publication
                };
                let publication = resolved.publication;
                match self.executor.write(resolved, write) {
                    Ok(task) => {
                        lane.writing = Some(Writing {
                            task,
                            stamp,
                            path,
                            publication,
                        });
                    }
                    Err(error) => self.finished.push_back(Finished {
                        stamp,
                        path,
                        result: SaveResult::Failed(error),
                    }),
                }
            }
        }
        if !self.active() {
            self.lanes.clear();
        }
        self.finished.pop_front()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn wait_one_for_test(&mut self) {
        let task = self.resolving.values_mut().next().map(|r| &mut r.task);
        if let Some(task) = task {
            let running = std::mem::replace(
                task,
                OperationTask::ready(Err("Waiting in the test helper.".into())),
            );
            *task = OperationTask::ready(running.finish_for_test());
        } else if let Some(task) = self
            .lanes
            .values_mut()
            .find_map(|lane| lane.writing.as_mut().map(|w| &mut w.task))
        {
            let running = std::mem::replace(
                task,
                OperationTask::ready(Err("Waiting in the test helper.".into())),
            );
            *task = OperationTask::ready(running.finish_for_test());
        }
    }
}
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
pub struct SaveScript {
    resolutions: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<SaveResolution>>>,
    writes: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<SaveWrite>>>,
}
#[cfg(any(test, feature = "test-support"))]
pub struct SaveResolution {
    pub path: PathBuf,
    reply: std::sync::mpsc::Sender<Result<Resolved, String>>,
}
#[cfg(any(test, feature = "test-support"))]
impl SaveResolution {
    pub fn finish(self, result: Result<PathBuf, String>) {
        self.reply
            .send(result.map(Resolved::scripted))
            .expect("the save still owns its resolver");
    }
}
#[cfg(any(test, feature = "test-support"))]
pub struct SaveWrite {
    pub path: PathBuf,
    pub publication: Publication,
    resolved: Resolved,
    work: Write,
    reply: std::sync::mpsc::Sender<Result<bool, String>>,
}
#[cfg(any(test, feature = "test-support"))]
impl SaveWrite {
    pub fn finish(self) {
        self.reply
            .send((self.work)(self.resolved))
            .expect("the save still owns its writer");
    }
    pub fn finish_with(self, result: Result<(), String>) {
        self.reply
            .send(result.map(|()| true))
            .expect("the save still owns its writer");
    }
}
#[cfg(any(test, feature = "test-support"))]
impl SaveScript {
    pub fn take_resolution(&self) -> Option<SaveResolution> {
        self.resolutions.lock().unwrap().pop_front()
    }
    pub fn take_write(&self) -> Option<SaveWrite> {
        self.writes.lock().unwrap().pop_front()
    }
}
#[cfg(any(test, feature = "test-support"))]
impl Executor for SaveScript {
    fn request(&mut self) -> Result<Request, String> {
        Ok(Request::scripted())
    }
    fn retain_on_close(&self) -> bool {
        false
    }
    fn resolve(
        &mut self,
        path: PathBuf,
        _request: Request,
    ) -> Result<OperationTask<Resolved>, String> {
        let (reply, receive) = std::sync::mpsc::channel();
        self.resolutions
            .lock()
            .unwrap()
            .push_back(SaveResolution { path, reply });
        Ok(OperationTask::from_receiver(receive))
    }
    fn write(&mut self, resolved: Resolved, work: Write) -> Result<OperationTask<bool>, String> {
        let (reply, receive) = std::sync::mpsc::channel();
        self.writes.lock().unwrap().push_back(SaveWrite {
            path: resolved.destination.clone(),
            publication: resolved.publication,
            resolved,
            work,
            reply,
        });
        Ok(OperationTask::from_receiver(receive))
    }
}
#[cfg(any(test, feature = "test-support"))]
impl Saves {
    pub(super) fn script(&mut self) -> SaveScript {
        assert!(
            !self.pending(),
            "install the script before submitting a save"
        );
        let script = SaveScript::default();
        self.executor = Box::new(script.clone());
        script
    }
}

fn finished(job: Job, result: SaveResult) -> Finished {
    Finished {
        stamp: job.stamp,
        path: job.path,
        result,
    }
}

/// Resolves symlinks and aliases (or nearest existing ancestor + absent suffix for new files),
/// refusing links not owned by this UID or root so shared-folder links cannot redirect saves.
/// Run off the window thread: resolving a mounted filesystem may block.
pub fn resolve_destination(path: &Path) -> Result<PathBuf, String> {
    resolve_destination_trusting(path, own_or_system)
}

pub(super) fn own_or_system(owner: u32) -> bool {
    owner == 0 || owner == rustix::process::getuid().as_raw()
}

/// [`resolve_destination`], following only links whose owner `trusted`
/// accepts. Each component is looked at itself, never through a link.
pub(super) fn resolve_destination_trusting(
    path: &Path,
    trusted: impl Fn(u32) -> bool,
) -> Result<PathBuf, String> {
    use rustix::fs::{FileType, Mode, OFlags};
    use std::collections::VecDeque;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;
    // The kernel's own limit on links followed in one lookup.
    const LINKS: usize = 40;
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut resolved = PathBuf::from("/");
    let mut remaining: VecDeque<_> = absolute
        .components()
        .map(|component| component.as_os_str().to_owned())
        .collect();
    let mut followed = 0;
    while let Some(name) = remaining.pop_front() {
        match Path::new(&name).components().next() {
            Some(Component::Normal(_)) => {}
            Some(Component::ParentDir) => {
                resolved.pop();
                continue;
            }
            Some(Component::RootDir) => {
                resolved = PathBuf::from("/");
                continue;
            }
            _ => continue,
        }
        let candidate = resolved.join(&name);
        // Open a single O_PATH|O_NOFOLLOW fd for both owner check and readlink to prevent
        // symlink-swap TOCTOU.
        let entry = rustix::fs::open(
            &candidate,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .and_then(|handle| rustix::fs::fstat(&handle).map(|stat| (handle, stat)))
        .map_err(std::io::Error::from);
        match entry {
            Ok((handle, stat)) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                if !trusted(stat.st_uid) {
                    return Err(crate::localization::format(
                        "save.link_of_another_account",
                        &[("name", &name.to_string_lossy())],
                    ));
                }
                followed += 1;
                if followed > LINKS {
                    return Err(crate::localization::text(
                        "The save destination contains a symbolic-link loop.",
                    )
                    .into());
                }
                #[cfg(any(test, feature = "test-support"))]
                tests::between_owner_and_target(&candidate);
                let target = rustix::fs::readlinkat(&handle, c"", Vec::new())
                    .map_err(|e| std::io::Error::from(e).to_string())?;
                let target = Path::new(std::ffi::OsStr::from_bytes(target.as_bytes()));
                for component in target.components().rev() {
                    remaining.push_front(component.as_os_str().to_owned());
                }
            }
            Ok(_) => resolved = candidate,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Nothing below an absent name exists, so no link is left to
                // follow: the rest is the new file's name and folders.
                resolved = candidate;
                for name in remaining {
                    match Path::new(&name).components().next() {
                        Some(Component::Normal(_)) => resolved.push(name),
                        Some(Component::CurDir) | None => {}
                        _ => return Err(error.to_string()),
                    }
                }
                return Ok(resolved);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(resolved)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod tests {
    #![allow(dead_code, unused_imports)]
    use super::super::save_order::{Owner, Status};
    use super::*;
    use std::sync::mpsc::{channel, Sender};
    type LinkSwapHook = Box<dyn FnMut(&Path)>;
    thread_local! {
        static BETWEEN_OWNER_AND_TARGET: std::cell::RefCell<Option<LinkSwapHook>> =
            const { std::cell::RefCell::new(None) };
    }
    /// Runs a test's step after a link's owner was accepted and before its
    /// target is read, where another account could swap the link.
    pub(super) fn between_owner_and_target(link: &Path) {
        BETWEEN_OWNER_AND_TARGET.with_borrow_mut(|step| {
            if let Some(step) = step {
                step(link);
            }
        });
    }
    type Resolutions = Arc<Mutex<Vec<(PathBuf, Sender<Result<Resolved, String>>)>>>;
    type Writes = Arc<Mutex<Vec<(Resolved, Write, Sender<Result<bool, String>>)>>>;
    struct Script {
        resolutions: Resolutions,
        writes: Writes,
        directory: crate::test_support::Directory,
    }
    impl Executor for Script {
        fn request(&mut self) -> Result<Request, String> {
            Ok(Request::scripted())
        }
        fn retain_on_close(&self) -> bool {
            false
        }
        fn resolve(
            &mut self,
            path: PathBuf,
            _request: Request,
        ) -> Result<OperationTask<Resolved>, String> {
            let (send, receive) = channel();
            self.resolutions.lock().unwrap().push((path, send));
            Ok(OperationTask::from_receiver(receive))
        }
        fn write(
            &mut self,
            mut resolved: Resolved,
            work: Write,
        ) -> Result<OperationTask<bool>, String> {
            let (send, receive) = channel();
            resolved.destination = self.directory.join(resolved.destination);
            self.writes.lock().unwrap().push((resolved, work, send));
            Ok(OperationTask::from_receiver(receive))
        }
    }
    fn script() -> (Saves, Resolutions, Writes) {
        let resolutions = Arc::default();
        let writes = Arc::default();
        let saves = Saves::with_executor(Box::new(Script {
            resolutions: Arc::clone(&resolutions),
            writes: Arc::clone(&writes),
            directory: crate::test_support::Directory::new("document-script-stages"),
        }));
        (saves, resolutions, writes)
    }
    fn submit(saves: &mut Saves, id: u64, path: &str) {
        saves.submit(
            Stamp {
                id: SaveId(id),
                epoch: 0,
                revision: id,
            },
            path.into(),
            staged(empty_stage),
        );
    }
    fn resolve(resolutions: &Resolutions, at: usize, destination: &str) {
        resolutions.lock().unwrap()[at]
            .1
            .send(Ok(Resolved::scripted(destination.into())))
            .unwrap();
    }
    fn finish_write(writes: &Writes) {
        let (resolved, work, send) = writes.lock().unwrap().remove(0);
        send.send(work(resolved)).unwrap();
    }
    fn empty_stage(path: &Path) -> Result<Replacing, String> {
        Replacing::create(path).map_err(|error| error.to_string())
    }
    fn content_stage(path: &Path, content: &[u8]) -> Result<Replacing, String> {
        use std::io::Write;
        let mut stage = empty_stage(path)?;
        stage
            .write_all(content)
            .map_err(|error| error.to_string())?;
        Ok(stage)
    }
    fn native_service(root: &Path) -> Service {
        Service::from_owner(Owner::open(root).unwrap())
    }
    #[test]
    fn a_late_old_alias_never_writes_after_a_newer_save() {
        let (mut saves, resolutions, writes) = script();
        submit(&mut saves, 1, "alias");
        submit(&mut saves, 2, "target");
        resolve(&resolutions, 1, "resolved");
        assert!(saves.poll().is_none());
        finish_write(&writes);
        assert_eq!(saves.poll().unwrap().stamp.id, SaveId(2));
        resolve(&resolutions, 0, "resolved");
        assert_eq!(saves.poll().unwrap().result, SaveResult::Superseded);
        assert!(writes.lock().unwrap().is_empty());
        assert!(!saves.pending());
    }
    #[test]
    fn an_early_alias_serializes_and_coalesces_before_encoding() {
        let (mut saves, resolutions, writes) = script();
        submit(&mut saves, 1, "alias");
        resolve(&resolutions, 0, "resolved");
        saves.poll();
        submit(&mut saves, 2, "target");
        resolve(&resolutions, 1, "resolved");
        saves.poll();
        submit(&mut saves, 3, "target");
        resolve(&resolutions, 2, "resolved");
        assert_eq!(saves.poll().unwrap().stamp.id, SaveId(2));
        assert_eq!(writes.lock().unwrap().len(), 1);
        finish_write(&writes);
        assert_eq!(saves.poll().unwrap().stamp.id, SaveId(1));
        assert_eq!(writes.lock().unwrap().len(), 1);
        finish_write(&writes);
        assert_eq!(saves.poll().unwrap().stamp.id, SaveId(3));
        assert!(!saves.pending());
    }
    #[test]
    fn independent_destinations_do_not_wait_for_each_other() {
        let (mut saves, resolutions, writes) = script();
        submit(&mut saves, 1, "a");
        submit(&mut saves, 2, "b");
        resolve(&resolutions, 0, "resolved-a");
        resolve(&resolutions, 1, "resolved-b");
        saves.poll();
        assert_eq!(writes.lock().unwrap().len(), 2);
        finish_write(&writes);
        saves.poll();
        assert!(saves.pending());
        finish_write(&writes);
        saves.poll();
        assert!(!saves.pending());
    }
    #[test]
    fn resolving_one_requested_path_keeps_only_its_latest_snapshot() {
        let (mut saves, resolutions, writes) = script();
        submit(&mut saves, 1, "target");
        submit(&mut saves, 2, "target");
        assert_eq!(resolutions.lock().unwrap().len(), 1);
        assert_eq!(saves.poll().unwrap().result, SaveResult::Superseded);
        resolve(&resolutions, 0, "resolved");
        saves.poll();
        finish_write(&writes);
        assert_eq!(saves.poll().unwrap().stamp.id, SaveId(2));
    }
    #[test]
    fn filesystem_resolution_unifies_symlinks_and_lexical_aliases() {
        let directory = crate::test_support::Directory::new("save-aliases");
        let target = directory.join("picture.png");
        seeddesk_atomic_file::write(&target, b"old").unwrap();
        std::os::unix::fs::symlink(&target, directory.join("alias")).unwrap();
        assert_eq!(
            resolve_destination(&directory.join("alias")).unwrap(),
            resolve_destination(&target).unwrap()
        );
        assert_eq!(
            resolve_destination(&directory.join("./picture.png")).unwrap(),
            resolve_destination(&target).unwrap()
        );
        let absent = directory.join("new.png");
        std::os::unix::fs::symlink(&absent, directory.join("new-alias")).unwrap();
        assert_eq!(
            resolve_destination(&directory.join("new-alias")).unwrap(),
            resolve_destination(&absent).unwrap()
        );
    }
    #[test]
    fn resolution_follows_own_links_anywhere_on_the_path_as_the_kernel_would() {
        let directory = crate::test_support::Directory::new("save-own-links");
        let real = directory.join("real/inner");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink("real/inner", directory.join("folder")).unwrap();
        std::os::unix::fs::symlink("../elsewhere.png", real.join("picture.png")).unwrap();
        let base = resolve_destination(&directory.path).unwrap();
        let everyone = |_| true;
        assert_eq!(
            resolve_destination_trusting(&directory.join("folder/../new/name.png"), everyone)
                .unwrap(),
            base.join("real/new/name.png")
        );
        // A dangling relative link inside a linked folder names the new file.
        assert_eq!(
            resolve_destination_trusting(&directory.join("folder/picture.png"), everyone).unwrap(),
            base.join("real/elsewhere.png")
        );
        assert!(
            resolve_destination_trusting(&directory.join("absent/../x.png"), everyone).is_err()
        );
    }

    #[test]
    fn resolution_refuses_a_link_another_account_made_wherever_it_stands() {
        let directory = crate::test_support::Directory::new("save-foreign-links");
        // The scratch folder's own path may pass through links of the machine.
        let base = std::fs::canonicalize(&directory.path).unwrap();
        let elsewhere = base.join("home");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join("shared")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join(".bashrc"), elsewhere.join("pic.png")).unwrap();
        // A test cannot make a link another account owns: trust no owner.
        let nobody = |_| false;
        let refused = |name: &str| {
            crate::localization::format("save.link_of_another_account", &[("name", name)])
        };
        assert_eq!(
            resolve_destination_trusting(&elsewhere.join("pic.png"), nobody),
            Err(refused("pic.png"))
        );
        assert_eq!(
            resolve_destination_trusting(&base.join("shared/new.png"), nobody),
            Err(refused("shared"))
        );
        assert_eq!(
            resolve_destination_trusting(&elsewhere.join("new.png"), nobody),
            Ok(elsewhere.join("new.png"))
        );
    }

    #[test]
    fn a_link_swapped_after_its_owner_was_accepted_is_followed_where_the_accepted_one_led() {
        let directory = crate::test_support::Directory::new("save-swapped-link");
        // The scratch folder's own path may pass through links of the machine.
        let base = std::fs::canonicalize(&directory.path).unwrap();
        std::fs::create_dir(base.join("mine")).unwrap();
        std::fs::create_dir(base.join("theirs")).unwrap();
        let link = base.join("pic.png");
        std::os::unix::fs::symlink("mine/pic.png", &link).unwrap();
        let swapped = link.clone();
        BETWEEN_OWNER_AND_TARGET.set(Some(Box::new(move |checked: &Path| {
            if checked == swapped {
                std::fs::remove_file(checked).unwrap();
                std::os::unix::fs::symlink("theirs/pic.png", checked).unwrap();
            }
        })));
        let resolved = resolve_destination_trusting(&link, |_| true);
        BETWEEN_OWNER_AND_TARGET.set(None);

        assert_eq!(resolved, Ok(base.join("mine/pic.png")));
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("theirs/pic.png")
        );
    }

    #[test]
    fn resolution_stops_at_a_link_loop() {
        let directory = crate::test_support::Directory::new("save-link-loop");
        std::os::unix::fs::symlink("b", directory.join("a")).unwrap();
        std::os::unix::fs::symlink("a", directory.join("b")).unwrap();
        assert_eq!(
            resolve_destination(&directory.join("a")),
            Err(
                crate::localization::text("The save destination contains a symbolic-link loop.")
                    .to_owned()
            )
        );
    }

    fn flow() -> (super::super::Flow, Resolutions, Writes) {
        let (saves, resolutions, writes) = script();
        let mut flow = super::super::Flow::unkept(super::super::Kind::new(
            "Paint",
            "picture",
            crate::files::Filter::named("Pictures", ["png"]),
            "unused",
        ));
        flow.saves = saves;
        (flow, resolutions, writes)
    }
    #[test]
    fn a_saved_old_revision_reasks_before_a_later_save_can_leave() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = flow();
        let now = std::time::Instant::now();
        flow.changed(now);
        flow.save_in_background("picture.png".into(), empty_stage);
        assert_eq!(flow.close(), Step::Nothing);
        assert!(!flow.standing());
        resolve(&resolutions, 0, "picture.png");
        assert!(flow.poll_save().is_none());
        flow.changed(now);
        finish_write(&writes);
        let receipt = flow.poll_save().unwrap();
        assert!(receipt.current);
        assert_eq!(receipt.step, Step::Nothing);
        assert!(flow.unsaved());
        assert_eq!(flow.path(), Some(Path::new("picture.png")));
        assert!(flow.then.is_some());
        assert!(
            flow.standing(),
            "later edits require a fresh leave decision"
        );
        assert!(flow.then_save.is_none());
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 1, "picture.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
        assert!(
            flow.standing(),
            "an unrelated Save never executes the old leave"
        );
        assert!(!flow.unsaved());
        assert!(matches!(
            flow.answer(super::super::Unsaved::Save),
            Step::Save(_)
        ));
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 2, "picture.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Close);
    }
    #[test]
    fn replacement_cancel_and_external_drafts_fence_save_settlement() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = flow();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("a.png".into(), empty_stage);
        flow.close();
        flow.cancel_pending_leave();
        resolve(&resolutions, 0, "a.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
        flow.changed(std::time::Instant::now());
        flow.save_in_background("b.png".into(), empty_stage);
        resolve(&resolutions, 1, "b.png");
        flow.poll_save();
        flow.started();
        finish_write(&writes);
        assert!(!flow.poll_save().unwrap().current);
        assert!(flow.path().is_none());
        flow.changed(std::time::Instant::now());
        flow.save_in_background("c.png".into(), empty_stage);
        flow.close();
        flow.set_external_unsaved(true);
        resolve(&resolutions, 2, "c.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
        assert!(flow.then.is_some());
        assert!(
            flow.standing(),
            "the external draft needs a fresh leave decision"
        );
        assert!(flow.then_save.is_none());
    }
    #[test]
    fn failures_keep_retry_and_superseded_targets_do_not_adopt_paths() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = flow();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("a.png".into(), |_| Err("disk full".into()));
        flow.close();
        resolve(&resolutions, 0, "a.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(
            flow.poll_save().unwrap().result,
            SaveResult::Failed("disk full".into())
        );
        assert!(flow.then.is_some());
        assert!(flow.unsaved());
        flow.save_in_background("a.png".into(), empty_stage);
        flow.save_in_background("b.png".into(), empty_stage);
        resolve(&resolutions, 1, "a.png");
        flow.poll_save();
        finish_write(&writes);
        assert!(!flow.poll_save().unwrap().current);
        assert!(flow.path().is_none());
        resolve(&resolutions, 2, "b.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Close);
        assert_eq!(flow.path(), Some(Path::new("b.png")));
    }

    fn failed_close_save() -> (super::super::Flow, Resolutions, Writes) {
        use super::super::{Step, Unsaved};
        let (mut flow, resolutions, writes) = flow();
        flow.opened(Path::new("picture.png"));
        flow.changed(std::time::Instant::now());
        assert_eq!(flow.close(), Step::Nothing);
        assert!(flow.standing());
        assert_eq!(flow.answer(Unsaved::Save), Step::Save("picture.png".into()));
        flow.save_in_background("picture.png".into(), |_| Err("cannot encode".into()));
        resolve(&resolutions, 0, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        let failed = flow.poll_save().unwrap();
        assert!(failed.current);
        assert_eq!(failed.result, SaveResult::Failed("cannot encode".into()));
        assert_eq!(failed.step, Step::Nothing);
        assert!(flow.unsaved());
        assert!(!flow.standing());
        (flow, resolutions, writes)
    }

    #[test]
    fn correcting_a_failed_leave_save_and_retrying_saves_the_new_revision_before_close() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = failed_close_save();
        flow.changed(std::time::Instant::now());
        let corrected_revision = flow.revision();
        assert_eq!(flow.save(), Step::Save("picture.png".into()));
        flow.save_in_background("picture.png".into(), empty_stage);
        assert!(flow.unsaved());
        resolve(&resolutions, 1, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        let saved = flow.poll_save().unwrap();
        assert_eq!(saved.revision, corrected_revision);
        assert_eq!(saved.result, SaveResult::Written);
        assert_eq!(saved.step, Step::Close);
        assert!(!flow.unsaved());
        assert!(flow.then.is_none());
        assert!(flow.poll_save().is_none(), "the close is delivered once");
    }

    #[test]
    fn a_failed_retry_keeps_the_leave_for_another_corrected_save() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = failed_close_save();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("picture.png".into(), |_| Err("disk full".into()));
        resolve(&resolutions, 1, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        let failed = flow.poll_save().unwrap();
        assert_eq!(failed.result, SaveResult::Failed("disk full".into()));
        assert_eq!(failed.step, Step::Nothing);
        assert!(flow.unsaved());
        assert!(flow.then.is_some());
        flow.changed(std::time::Instant::now());
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 2, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Close);
    }

    #[test]
    fn a_new_leave_question_replaces_failed_retry_and_cancel_ends_it() {
        use super::super::{Step, Then, Unsaved};
        for requested in [Then::Close, Then::New, Then::Open("other.png".into())] {
            let (mut flow, resolutions, writes) = failed_close_save();
            flow.changed(std::time::Instant::now());
            let step = match &requested {
                Then::Close => flow.close(),
                Then::New => flow.new_document(),
                Then::Open(path) => flow.open_path(path.clone()),
                Then::Recover => unreachable!(),
            };
            assert_eq!(step, Step::Nothing);
            assert!(flow.standing());
            assert_eq!(flow.then, Some(requested.clone()));
            // Saving without answering this new question cannot reuse the
            // failed Close's authority, even when the new revision is saved.
            flow.save_in_background("picture.png".into(), empty_stage);
            resolve(&resolutions, 1, "picture.png");
            assert!(flow.poll_save().is_none());
            finish_write(&writes);
            assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
            assert!(flow.standing());
            assert_eq!(flow.answer(Unsaved::Cancel), Step::Nothing);
            assert!(!flow.standing());
            assert!(flow.then.is_none());
            flow.changed(std::time::Instant::now());
            flow.save_in_background("picture.png".into(), empty_stage);
            resolve(&resolutions, 2, "picture.png");
            assert!(flow.poll_save().is_none());
            finish_write(&writes);
            assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
        }
    }

    #[test]
    fn a_new_close_after_a_failed_save_needs_one_answer_and_leaves_once() {
        use super::super::{Step, Unsaved};
        let (mut flow, resolutions, writes) = failed_close_save();
        flow.changed(std::time::Instant::now());
        assert_eq!(flow.close(), Step::Nothing);
        assert!(flow.standing());
        assert_eq!(flow.answer(Unsaved::Save), Step::Save("picture.png".into()));
        assert!(!flow.standing());
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 1, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Close);
        assert!(flow.then.is_none());
        assert!(flow.poll_save().is_none());
    }

    #[test]
    fn a_new_open_chooser_ends_failed_close_retry_before_choosing_a_file() {
        let (mut flow, _, _) = failed_close_save();
        flow.open();
        assert!(flow.asking());
        assert!(flow.then.is_none());
        assert!(!flow.leave_save_requested);
    }

    #[test]
    fn cancelling_save_as_ends_failed_retry_without_superseding_a_pending_read() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = failed_close_save();
        let reading = flow.begin_read();
        flow.save_as();
        assert!(flow.asking());
        assert_eq!(
            flow.answered(crate::file_question::Answer::Cancelled),
            Step::Nothing
        );
        assert!(flow.read_is_current(&reading));
        assert!(flow.then.is_none());
        assert!(!flow.leave_save_requested);
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 1, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Nothing);
    }

    #[test]
    fn saving_newer_edits_while_the_leave_save_is_in_flight_does_not_close() {
        use super::super::Step;
        let (mut flow, resolutions, writes) = flow();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("picture.png".into(), empty_stage);
        flow.close();
        resolve(&resolutions, 0, "picture.png");
        assert!(flow.poll_save().is_none());
        flow.changed(std::time::Instant::now());
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 1, "picture.png");
        assert!(flow.poll_save().is_none());
        finish_write(&writes);
        let old = flow.poll_save().unwrap();
        assert!(!old.current);
        assert_eq!(old.step, Step::Nothing);
        assert!(flow.unsaved());
        finish_write(&writes);
        let newest = flow.poll_save().unwrap();
        assert!(newest.current);
        assert_eq!(newest.step, Step::Nothing);
        assert!(!flow.unsaved());
        assert!(flow.then.is_none());
    }

    #[test]
    fn process_exit_finishes_a_save_issued_before_discard_and_close() {
        process_exit_finishes_a_save_issued_before_discard_and_close_case(|| {
            crate::document::recovery::finish_drains();
            std::process::exit(0)
        });
    }

    pub fn process_exit_finishes_a_save_issued_before_discard_and_close_case(finish: fn() -> !) {
        const CHILD: &str = "SEEDDESK_TEST_EXPLICIT_SAVE_EXIT";
        if let Some(directory) = std::env::var_os(CHILD) {
            let phase = std::env::var("SEEDDESK_TEST_SAVE_EXIT_PHASE").unwrap();
            let path = PathBuf::from(directory).join(format!("{phase}.txt"));
            let mut flow: super::super::Flow = super::super::Flow::unkept(super::super::Kind::new(
                "Example",
                "document",
                crate::files::Filter::named("Documents", ["txt"]),
                "unused",
            ));
            flow.saves = Saves::with_service(native_service(&path.parent().unwrap().join("order")));
            let (entered, running) = channel();
            let (release, released) = channel();
            let now = std::time::Instant::now();
            flow.changed(now);
            flow.save_in_background(path.clone(), move |destination| {
                entered.send(()).unwrap();
                released.recv().unwrap();
                content_stage(destination, b"first")
            });
            if phase != "resolving" {
                flow.saves.wait_one_for_test();
                flow.poll_save();
                running.recv().unwrap();
            }
            if phase == "queued" {
                flow.changed(now);
                flow.save_in_background(path.clone(), |destination| {
                    content_stage(destination, b"latest")
                });
                flow.saves.wait_one_for_test();
                flow.poll_save();
                assert!(flow.saves.lanes.values().any(|lane| lane.queued.is_some()));
            }
            flow.changed(now);
            assert_eq!(flow.close(), super::super::Step::Nothing);
            assert!(flow.standing());
            assert_eq!(
                flow.answer(super::super::Unsaved::Discard),
                super::super::Step::Close
            );
            drop(flow);
            if phase == "resolving" {
                running.recv().unwrap();
            }
            release.send(()).unwrap();
            // Every real application reaches this only after its windows go.
            finish();
        }
        let directory = crate::test_support::Directory::new("explicit-save-at-exit");
        let name = std::thread::current().name().unwrap().to_owned();
        for phase in ["resolving", "writing", "queued"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1"])
                .env(CHILD, &directory.path)
                .env("SEEDDESK_TEST_SAVE_EXIT_PHASE", phase)
                .spawn()
                .unwrap();
            let child = crate::child::ReapChild(&mut child);
            assert!(child.0.wait().unwrap().success());
            let expected: &[u8] = if phase == "queued" {
                b"latest"
            } else {
                b"first"
            };
            assert_eq!(
                std::fs::read(directory.join(format!("{phase}.txt"))).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn read_receipts_reject_edits_replacements_second_reads_and_foreign_flows() {
        let (mut flow, _, _) = flow();
        let receipt = flow.begin_read();
        assert!(flow.read_is_current(&receipt));
        assert!(!flow.read_was_superseded(&receipt));
        let second = flow.begin_read();
        assert!(!flow.read_is_current(&receipt));
        assert!(flow.read_was_superseded(&receipt));
        flow.changed(std::time::Instant::now());
        assert!(!flow.read_is_current(&second));
        assert!(
            !flow.read_was_superseded(&second),
            "an edit only stales the snapshot"
        );
        let third = flow.begin_read();
        flow.started();
        assert!(!flow.read_is_current(&third));
        assert!(flow.read_was_superseded(&third));
        let fourth = flow.begin_read();
        let (other, _, _) = self::flow();
        assert!(!other.read_is_current(&fourth));
        assert!(other.read_was_superseded(&fourth));
        assert!(flow
            .open_failed_for(&fourth, Path::new("missing.png"), true)
            .is_some());
        assert!(!flow.read_is_current(&fourth));
    }
    #[test]
    fn stopped_resolution_reports_failure_once_and_retains_retry() {
        let (mut flow, resolutions, writes) = flow();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("a.png".into(), empty_stage);
        flow.close();
        resolutions.lock().unwrap().clear();
        let completion = flow.poll_save().unwrap();
        assert!(completion.current);
        assert!(matches!(completion.result, SaveResult::Failed(_)));
        assert!(flow.then.is_some());
        assert!(flow.unsaved());
        assert!(flow.poll_save().is_none());
        assert!(writes.lock().unwrap().is_empty());
    }
    #[test]
    fn a_draft_recovery_revision_also_fences_a_completed_save() {
        let (mut flow, resolutions, writes) = flow();
        flow.changed(std::time::Instant::now());
        flow.save_in_background("a.png".into(), empty_stage);
        flow.close();
        resolve(&resolutions, 0, "a.png");
        flow.poll_save();
        flow.recovery_changed(std::time::Instant::now());
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, super::super::Step::Nothing);
        assert!(flow.unsaved());
        assert!(flow.then.is_some());
    }
    #[test]
    fn test_only_drain_settles_real_writes_without_polling_or_sleeping() {
        let directory = crate::test_support::Directory::new("save-drain");
        let (mut flow, _, _) = flow();
        flow.saves = Saves::with_service(native_service(&directory.join("order")));
        flow.changed(std::time::Instant::now());
        let first = directory.join("first");
        let second = directory.join("second");
        flow.save_in_background(first.clone(), |path| content_stage(path, b"one"));
        flow.save_in_background(second.clone(), |path| content_stage(path, b"two"));
        let completions = flow.finish_saves_for_test();
        assert_eq!(completions.len(), 2);
        assert!(completions
            .iter()
            .all(|completion| completion.result == SaveResult::Written));
        assert_eq!(
            completions
                .iter()
                .filter(|completion| completion.current)
                .count(),
            1
        );
        assert_eq!(flow.path(), Some(second.as_path()));
        assert!(!flow.saves_pending());
        assert_eq!(std::fs::read(first).unwrap(), b"one");
        assert_eq!(std::fs::read(second).unwrap(), b"two");
    }

    #[test]
    fn application_script_delivers_through_the_normal_flow_settlement() {
        let directory = crate::test_support::Directory::new("document-public-script");
        let path = directory.join("picture");
        let (mut flow, _, _) = flow();
        let script = flow.script_saves_for_test();
        let now = std::time::Instant::now();
        flow.changed(now);
        flow.save_in_background(path.clone(), empty_stage);
        script.take_resolution().unwrap().finish(Ok(path));
        assert!(flow.poll_save().is_none());
        flow.changed(now);
        script.take_write().unwrap().finish();
        let completion = flow.poll_save().unwrap();
        assert!(completion.current);
        assert_eq!(completion.result, SaveResult::Written);
        assert!(flow.unsaved());
        assert!(!flow.saves_pending());
    }

    fn stamp(id: u64) -> Stamp {
        Stamp {
            id: SaveId(id),
            epoch: 0,
            revision: id,
        }
    }

    fn finish_native(saves: &mut Saves) -> Finished {
        loop {
            saves.wait_one_for_test();
            if let Some(finished) = saves.poll() {
                return finished;
            }
            assert!(
                saves.active(),
                "a native save retains its worker until settlement"
            );
        }
    }

    #[test]
    fn independent_native_flows_supersede_an_older_stage_even_when_the_newer_producer_fails() {
        for later_fails in [false, true] {
            let directory = crate::test_support::Directory::new("document-native-order");
            let root = directory.join("order");
            let path = directory.join("note");
            seeddesk_atomic_file::write(&path, b"original").unwrap();
            let mut first = Saves::with_service(native_service(&root));
            let mut second = Saves::with_service(native_service(&root));
            let (entered, started) = channel();
            let (release, released) = channel();
            first.submit(
                stamp(1),
                path.clone(),
                staged(move |path| {
                    let stage = content_stage(path, b"earlier")?;
                    entered.send(()).unwrap();
                    released.recv().unwrap();
                    Ok(stage)
                }),
            );
            first.wait_one_for_test();
            assert!(first.poll().is_none());
            started.recv().unwrap();
            second.submit(
                stamp(1),
                path.clone(),
                staged(move |path| {
                    if later_fails {
                        Err("cannot encode".into())
                    } else {
                        content_stage(path, b"later")
                    }
                }),
            );
            let newer = finish_native(&mut second);
            assert_eq!(
                newer.result,
                if later_fails {
                    SaveResult::Failed("cannot encode".into())
                } else {
                    SaveResult::Written
                }
            );
            release.send(()).unwrap();
            let older = finish_native(&mut first);
            assert_eq!(older.result, SaveResult::Superseded);
            assert_eq!(
                std::fs::read(path).unwrap(),
                if later_fails {
                    b"original".as_slice()
                } else {
                    b"later".as_slice()
                }
            );
            assert!(!first.pending());
            assert!(!second.pending());
        }
    }

    #[test]
    fn a_coalesced_native_snapshot_gets_its_own_admission_before_encoding() {
        let directory = crate::test_support::Directory::new("document-native-coalescing");
        let path = directory.join("note");
        let mut saves = Saves::with_service(native_service(&directory.join("order")));
        saves.submit(
            stamp(1),
            path.clone(),
            Box::new(|_| panic!("the coalesced old snapshot must never encode")),
        );
        saves.submit(
            stamp(2),
            path.clone(),
            staged(|path| content_stage(path, b"latest")),
        );
        assert_eq!(saves.poll().unwrap().result, SaveResult::Superseded);
        let latest = finish_native(&mut saves);
        assert_eq!(latest.stamp.id, SaveId(2));
        assert_eq!(latest.result, SaveResult::Written);
        assert_eq!(std::fs::read(path).unwrap(), b"latest");
        assert!(!saves.pending());
    }

    #[test]
    fn preparation_and_unavailability_refuse_requests_without_replaying_them_when_ready() {
        let directory = crate::test_support::Directory::new("document-startup-refusal");
        let root = directory.join("order");
        let path = directory.join("note");
        let (service, script) = Service::script_for_test();
        let mut saves = Saves::with_service(service.clone());
        saves.submit(
            stamp(1),
            path.clone(),
            Box::new(|_| panic!("preparing never accepts work")),
        );
        assert!(matches!(
            saves.poll().unwrap().result,
            SaveResult::Failed(_)
        ));
        assert!(!saves.active());
        assert!(saves.resolving.is_empty());
        assert!(
            !root.exists(),
            "preparing and status polling create no filesystem state"
        );
        script
            .take_preparation()
            .unwrap()
            .finish(Err("unavailable".into()));
        saves.submit(
            stamp(2),
            path.clone(),
            Box::new(|_| panic!("unavailable never accepts work")),
        );
        assert!(matches!(
            saves.poll().unwrap().result,
            SaveResult::Failed(_)
        ));
        assert!(!saves.pending());
        assert!(!root.exists());
        assert!(script.take_preparation().is_none());
        assert!(service.retry());
        assert!(matches!(service.status(), Status::Preparing));
        let owner = Owner::open(&root).unwrap();
        script.take_preparation().unwrap().finish(Ok(owner));
        assert!(matches!(service.status(), Status::Ready(_)));
        assert!(
            saves.poll().is_none(),
            "readiness never replays rejected requests"
        );
        assert!(!path.exists());
        saves.submit(
            stamp(3),
            path.clone(),
            staged(|path| content_stage(path, b"explicit retry")),
        );
        let saved = finish_native(&mut saves);
        assert_eq!(saved.stamp.id, SaveId(3));
        assert_eq!(saved.result, SaveResult::Written);
        assert_eq!(std::fs::read(path).unwrap(), b"explicit retry");
    }

    #[test]
    fn a_superseded_leave_save_keeps_the_draft_and_can_retry_before_closing() {
        use super::super::{Step, Unsaved};
        let (mut flow, resolutions, writes) = flow();
        flow.opened(Path::new("picture.png"));
        flow.changed(std::time::Instant::now());
        flow.close();
        assert_eq!(flow.answer(Unsaved::Save), Step::Save("picture.png".into()));
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 0, "picture.png");
        flow.poll_save();
        let (_, _, reply) = writes.lock().unwrap().remove(0);
        reply.send(Ok(false)).unwrap();
        let completion = flow.poll_save().unwrap();
        assert_eq!(completion.result, SaveResult::Superseded);
        assert_eq!(completion.step, Step::Nothing);
        assert!(flow.unsaved());
        assert!(flow.then_save.is_none());
        assert!(flow.leave_save_requested);
        assert_eq!(flow.save(), Step::Save("picture.png".into()));
        flow.save_in_background("picture.png".into(), empty_stage);
        resolve(&resolutions, 1, "picture.png");
        flow.poll_save();
        finish_write(&writes);
        assert_eq!(flow.poll_save().unwrap().step, Step::Close);
        assert!(!flow.unsaved());
    }

    fn native_flow(service: Service) -> super::super::Flow {
        super::super::Flow::unkept(super::super::Kind::new(
            "Example",
            "document",
            crate::files::Filter::named("Documents", ["txt"]),
            "unused",
        ))
        .with_save_order(service)
    }

    #[test]
    fn a_deferred_snapshot_after_another_windows_publication_retains_its_dirty_receipt() {
        let directory = crate::test_support::Directory::new("document-deferred-native-save");
        let path = directory.join("note");
        let service = native_service(&directory.join("order"));
        let mut earlier = native_flow(service.clone());
        earlier.changed(std::time::Instant::now());
        let permit = earlier.prepare_save().unwrap();
        let original_id = permit.id();
        let original_revision = permit.revision();
        earlier.changed(std::time::Instant::now());
        let mut later = native_flow(service);
        later.changed(std::time::Instant::now());
        later.save_in_background(path.clone(), |path| content_stage(path, b"later window"));
        assert_eq!(later.finish_saves_for_test()[0].result, SaveResult::Written);
        assert_eq!(
            earlier.save_in_background_prepared(permit, path.clone(), |path| content_stage(
                path,
                b"earlier snapshot"
            )),
            original_id
        );
        let completion = earlier.finish_saves_for_test().remove(0);
        assert_eq!(completion.id, original_id);
        assert_eq!(completion.revision, original_revision);
        assert_eq!(completion.result, SaveResult::Superseded);
        assert_eq!(completion.step, super::super::Step::Nothing);
        assert!(earlier.unsaved());
        assert!(earlier.path().is_none());
        assert_eq!(std::fs::read(path).unwrap(), b"later window");
    }

    #[test]
    fn a_late_prepared_submission_never_replaces_a_newer_local_request_or_leave() {
        use super::super::{Step, Unsaved};
        let directory = crate::test_support::Directory::new("document-prepared-local-order");
        let path = directory.join("note.txt");
        let mut flow = native_flow(native_service(&directory.join("order")));
        flow.opened(&path);
        flow.changed(std::time::Instant::now());
        flow.close();
        assert_eq!(flow.answer(Unsaved::Save), Step::Save(path.clone()));
        let older = flow.prepare_save().unwrap();
        flow.changed(std::time::Instant::now());
        let newer = flow.prepare_save().unwrap();
        let newer_id = newer.id();
        flow.save_in_background_message_prepared(newer, path.clone(), |path| {
            content_stage(path, b"new snapshot").map_err(Into::into)
        });
        assert_eq!(flow.finish_saves_for_test()[0].result, SaveResult::Written);
        flow.changed(std::time::Instant::now());
        flow.save_in_background_prepared(older, path.clone(), |path| {
            content_stage(path, b"old snapshot")
        });
        let old_completion = flow.finish_saves_for_test().remove(0);
        assert!(!old_completion.current);
        assert_eq!(old_completion.result, SaveResult::Superseded);
        assert_eq!(old_completion.step, Step::Nothing);
        assert_eq!(flow.latest_save.unwrap().id, newer_id);
        assert!(flow.unsaved());
        assert!(flow.then.is_none());
        assert_eq!(std::fs::read(path).unwrap(), b"new snapshot");
    }

    #[test]
    fn a_prepared_receipt_from_a_replaced_document_cannot_settle_an_equal_revision() {
        use super::super::Step;
        let directory = crate::test_support::Directory::new("document-prepared-epoch");
        let path = directory.join("old-note");
        let mut flow = native_flow(native_service(&directory.join("order")));
        flow.changed(std::time::Instant::now());
        let old = flow.prepare_save().unwrap();
        let revision = old.revision();
        flow.started();
        flow.changed(std::time::Instant::now());
        // Independent documents may have equal counters; the epoch is what
        // distinguishes this replacement from the prepared old snapshot.
        flow.revision = revision;
        flow.save_in_background_prepared(old, path.clone(), |path| {
            content_stage(path, b"old document")
        });
        let completion = flow.finish_saves_for_test().remove(0);
        assert_eq!(completion.result, SaveResult::Written);
        assert!(!completion.current);
        assert_eq!(completion.step, Step::Nothing);
        assert!(flow.unsaved());
        assert!(flow.path().is_none());
        assert_eq!(std::fs::read(path).unwrap(), b"old document");
    }

    #[test]
    fn preparing_a_deferred_save_refuses_before_reserving_a_flow_request() {
        let (service, script) = Service::script_for_test();
        let mut flow = native_flow(service);
        assert!(flow.prepare_save().is_err());
        assert_eq!(flow.next_save, 0);
        assert!(flow.latest_save.is_none());
        assert!(!flow.saves_pending());
        script
            .take_preparation()
            .unwrap()
            .finish(Err("unavailable".into()));
        assert!(flow.prepare_save().is_err());
        assert_eq!(flow.next_save, 0);
        assert!(!flow.saves_pending());
    }

    #[test]
    fn an_older_prepared_submission_cannot_coalesce_over_a_newer_resolver() {
        let directory = crate::test_support::Directory::new("document-prepared-resolver-order");
        let path = directory.join("note");
        let mut flow = native_flow(native_service(&directory.join("order")));
        flow.changed(std::time::Instant::now());
        let older = flow.prepare_save().unwrap();
        let newer = flow.prepare_save().unwrap();
        let newer_id = newer.id();
        flow.save_in_background_prepared(newer, path.clone(), |path| content_stage(path, b"newer"));
        // No poll has consumed the newer resolver, regardless of whether its
        // worker already finished. The old producer must not replace its job.
        flow.save_in_background_prepared(older, path.clone(), |_| {
            panic!("the older producer must not encode")
        });
        let completed = flow.finish_saves_for_test();
        assert!(completed
            .iter()
            .any(|done| done.result == SaveResult::Superseded && !done.current));
        assert!(completed
            .iter()
            .any(|done| done.id == newer_id && done.result == SaveResult::Written));
        assert_eq!(std::fs::read(path).unwrap(), b"newer");
    }

    #[test]
    fn binding_an_owned_transform_snapshot_settles_close_but_keeps_later_edits_dirty() {
        use super::super::{Step, Unsaved};
        for edited_after_binding in [false, true] {
            let directory = crate::test_support::Directory::new("document-bind-owned-snapshot");
            let path = directory.join("picture.txt");
            let mut flow = native_flow(native_service(&directory.join("order")));
            flow.opened(&path);
            flow.changed(std::time::Instant::now());
            flow.close();
            assert_eq!(flow.answer(Unsaved::Save), Step::Save(path.clone()));
            let mut prepared = flow.prepare_save().unwrap();
            let initial = prepared.stamp;
            let intent = prepared.request.intent();
            let owner = prepared.owner.clone();
            let leave = flow.then_save;
            // The already-owned transform materializes its exact immutable
            // producer snapshot before this revision is bound on the GUI side.
            flow.changed(std::time::Instant::now());
            let snapshot = b"transformed snapshot".to_vec();
            let revision = flow.revision();
            assert!(flow.bind_prepared_save_snapshot(&mut prepared, revision));
            assert_eq!(
                prepared.stamp,
                Stamp {
                    revision,
                    ..initial
                }
            );
            assert_eq!(flow.latest_save, Some(prepared.stamp));
            assert_eq!(prepared.request.intent(), intent);
            assert!(Arc::ptr_eq(&owner, &prepared.owner));
            assert_eq!(flow.then_save, leave);
            if edited_after_binding {
                flow.changed(std::time::Instant::now());
            }
            flow.save_in_background_prepared(prepared, path.clone(), move |path| {
                content_stage(path, &snapshot)
            });
            let completion = flow.finish_saves_for_test().remove(0);
            assert_eq!(completion.id, initial.id);
            assert_eq!(completion.revision, revision);
            assert_eq!(completion.result, SaveResult::Written);
            assert!(completion.current);
            assert_eq!(
                completion.step,
                if edited_after_binding {
                    Step::Nothing
                } else {
                    Step::Close
                }
            );
            assert_eq!(flow.unsaved(), edited_after_binding);
            assert_eq!(std::fs::read(path).unwrap(), b"transformed snapshot");
        }
    }

    #[test]
    fn rejected_snapshot_binding_preserves_the_permit_and_current_leave_authority() {
        use super::super::{Step, Unsaved};
        for refusal in [
            "stale revision",
            "newer save",
            "replacement document",
            "foreign flow",
        ] {
            let (mut flow, _, _) = self::flow();
            let path = Path::new("picture.png");
            flow.opened(path);
            flow.changed(std::time::Instant::now());
            flow.close();
            assert_eq!(flow.answer(Unsaved::Save), Step::Save(path.to_owned()));
            let mut prepared = flow.prepare_save().unwrap();
            let mut revision = flow.revision();
            match refusal {
                "stale revision" => revision += 1,
                "newer save" => {
                    let _newer = flow.prepare_save().unwrap();
                }
                "replacement document" => {
                    flow.started();
                    let replacement = Path::new("replacement.png");
                    flow.opened(replacement);
                    flow.changed(std::time::Instant::now());
                    flow.revision = revision;
                    flow.close();
                    assert_eq!(
                        flow.answer(Unsaved::Save),
                        Step::Save(replacement.to_owned())
                    );
                    let _replacement = flow.prepare_save().unwrap();
                }
                "foreign flow" => {
                    let (mut other, _, _) = self::flow();
                    other.opened(path);
                    other.changed(std::time::Instant::now());
                    prepared = other.prepare_save().unwrap();
                    assert_eq!(prepared.stamp, flow.latest_save.unwrap());
                }
                _ => unreachable!(),
            }
            let stamp = prepared.stamp;
            let intent = prepared.request.intent();
            let owner = prepared.owner.clone();
            let state = (
                flow.latest_save,
                flow.then_save,
                flow.then.clone(),
                flow.leave_save_requested,
                flow.revision(),
                flow.epoch,
                flow.unsaved(),
                flow.path().map(Path::to_owned),
            );
            assert!(
                !flow.bind_prepared_save_snapshot(&mut prepared, revision),
                "{refusal}"
            );
            assert_eq!(prepared.stamp, stamp, "{refusal}");
            assert_eq!(prepared.request.intent(), intent, "{refusal}");
            assert!(Arc::ptr_eq(&owner, &prepared.owner), "{refusal}");
            assert_eq!(
                (
                    flow.latest_save,
                    flow.then_save,
                    flow.then.clone(),
                    flow.leave_save_requested,
                    flow.revision(),
                    flow.epoch,
                    flow.unsaved(),
                    flow.path().map(Path::to_owned)
                ),
                state,
                "{refusal}"
            );
            assert!(!flow.saves_pending());
        }
    }

    #[test]
    fn flow_retries_failed_preparation_without_replaying_a_refused_save() {
        let directory = crate::test_support::Directory::new("document-flow-startup-retry");
        let path = directory.join("note");
        let (service, script) = Service::script_for_test();
        let mut flow = native_flow(service);
        assert!(!flow.retry_save_preparation());
        assert!(flow.prepare_save().is_err());
        script
            .take_preparation()
            .unwrap()
            .finish(Err("state unavailable".into()));
        assert!(flow.prepare_save().is_err());
        assert_eq!(flow.next_save, 0);
        assert!(flow.retry_save_preparation());
        let retry = script.take_preparation().unwrap();
        assert!(!flow.retry_save_preparation());
        assert!(flow.prepare_save().is_err());
        assert!(script.take_preparation().is_none());
        retry.finish(Ok(Owner::open(&directory.join("order")).unwrap()));
        assert!(!flow.retry_save_preparation());
        assert_eq!(flow.next_save, 0);
        assert!(!flow.saves_pending());
        assert!(flow.poll_save().is_none());
        assert!(!path.exists());
        let prepared = flow.prepare_save().unwrap();
        flow.save_in_background_prepared(prepared, path.clone(), |path| {
            content_stage(path, b"fresh deliberate save")
        });
        assert_eq!(flow.finish_saves_for_test()[0].result, SaveResult::Written);
        assert_eq!(std::fs::read(path).unwrap(), b"fresh deliberate save");
    }
}
