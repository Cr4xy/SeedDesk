//! Ordered user-file writes. A destination retains one running snapshot and
//! the newest waiting snapshot for each tab. Only polling and admission happen
//! on the window thread.
use crate::{
    document::LineEnding,
    remote::Answer,
    store::{DiskSignature, SaveClaim},
};
use seeddesk_app_documents::document::save_order::Publication;
use seeddesk_app_storage::owned_work::{self, RunWorkers};
use seeddesk_app_storage::saved::OperationTask;
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

#[derive(Clone, Copy, Debug, Default)]
pub enum Expected {
    #[default]
    Any,
    Missing,
    Known(DiskSignature),
}

#[derive(Clone, Debug)]
pub enum Problem {
    Failed(crate::messages::Notice),
    Changed(Option<DiskSignature>),
    Access(Box<seeddesk_atomic_file::AccessChange>),
}
impl From<String> for Problem {
    fn from(reason: String) -> Self {
        Self::Failed(reason.into())
    }
}

#[derive(Clone)]
pub struct Job {
    pub path: PathBuf,
    pub id: String,
    pub revision: crate::document::Version,
    pub ticket: u64,
    pub intent: seeddesk_app_documents::document::save_order::Intent,
    pub owner: Option<seeddesk_app_documents::document::save_order::Owner>,
    pub closing: bool,
    pub text: Arc<str>,
    pub ending: LineEnding,
    pub encoding: crate::representation::Encoding,
    pub _claim: SaveClaim,
    pub in_place: bool,
    /// [`Publication::New`] for a name the person chose because nothing
    /// stood there: whatever appeared there meanwhile is left alone.
    pub publication: Publication,
    pub expected: Expected,
    pub access_consent: Option<seeddesk_atomic_file::AccessChange>,
}
impl Job {
    fn execute(&self) -> Result<DiskSignature, Problem> {
        let destination = if self.in_place {
            self.path.clone()
        } else {
            seeddesk_app_documents::document::resolve_destination(&self.path)
                .map_err(|error| self.problem(std::io::Error::other(error)))?
        };
        let owner = self.owner.as_ref().ok_or_else(|| {
            Problem::Failed(crate::messages::notice(
                "File saving has not been prepared. Your draft was kept.",
                &[],
            ))
        })?;
        let text = match self.ending {
            LineEnding::Lf => std::borrow::Cow::Borrowed(self.text.as_ref()),
            LineEnding::CrLf => std::borrow::Cow::Owned(self.text.replace('\n', "\r\n")),
        };
        let bytes = self.encoding.encode(&text);
        if self.in_place || crate::remote::writes_in_place(&destination) {
            let admission = owner
                .admit_in_place(&destination, self.intent)
                .map_err(|error| self.problem(error))?;
            return match admission.write_in_place(|resolved| {
                Ok(crate::remote::write(
                    resolved,
                    &bytes,
                    self.expected,
                    self.publication == Publication::New,
                ))
            }) {
                Ok(Some(written)) => written,
                Ok(None) => Err(Problem::Failed(superseded())),
                Err(error) => Err(self.problem(error)),
            };
        }
        let admission = owner
            .admit(&destination, self.intent)
            .map_err(|error| self.problem(error))?;
        use std::io::Write;
        let mut stage =
            seeddesk_atomic_file::PinnedReplacing::create_exact(admission.destination())
                .map_err(|error| self.problem(error))?;
        if self.publication != Publication::New {
            check_expected(stage.original_file(), self.expected)?;
        }
        if let Some(consent) = &self.access_consent {
            stage = stage.with_access_consent(consent.clone());
        }
        stage
            .write_all(&bytes)
            .map_err(|error| self.problem(error))?;
        let receipt = admission
            .publish_pinned(stage, self.publication)
            .map_err(|error| self.problem(error))?
            .ok_or_else(|| Problem::Failed(superseded()))?;
        verified_written(receipt.file, &bytes)
    }

    fn problem(&self, error: std::io::Error) -> Problem {
        if let Some(change) = seeddesk_atomic_file::access_change(&error) {
            return Problem::Access(Box::new(change.clone()));
        }
        if seeddesk_atomic_file::destination_changed(&error) {
            return Problem::Changed(observed(&self.path));
        }
        Problem::Failed(self.failure(error))
    }
    fn failure(&self, error: std::io::Error) -> crate::messages::Notice {
        crate::messages::path_error(
            "cannot save {path}: {error}",
            &self.path,
            error,
            "cannot save this file.",
        )
    }
    fn answer(mut self, result: Result<DiskSignature, Problem>) -> Answer {
        let result = match result {
            Err(problem @ Problem::Changed(_)) | Err(problem @ Problem::Access(_)) => {
                match &problem {
                    Problem::Changed(observed) => {
                        self.expected = observed.map_or(Expected::Missing, Expected::Known)
                    }
                    Problem::Access(change) => self.access_consent = Some(change.as_ref().clone()),
                    Problem::Failed(_) => unreachable!(),
                }
                return Answer::Question {
                    job: Box::new(self),
                    problem,
                };
            }
            Err(Problem::Failed(notice)) => Err(notice),
            Ok(signature) => Ok(signature),
        };
        Answer::Write {
            path: self.path,
            id: self.id,
            revision: self.revision,
            ticket: self.ticket,
            closing: self.closing,
            result,
        }
    }
}
/// A tab's saves queued behind the one that created their free name replace
/// the tab's own file from then on; another tab's still only create it.
fn promote(queued: &mut VecDeque<Job>, finished: &Job, written: Option<&DiskSignature>) {
    if let Some(signature) = written {
        for job in queued.iter_mut().filter(|job| job.id == finished.id) {
            job.expected = Expected::Known(*signature);
            if finished.publication == Publication::New {
                job.publication = Publication::Replace;
            }
        }
    }
}
fn superseded() -> crate::messages::Notice {
    crate::messages::notice("A newer save was requested for this file. This earlier text was not written; your draft still needs saving.", &[])
}

struct Lane {
    job: Job,
    task: Option<OperationTask<DiskSignature, Problem>>,
    finished: Option<std::sync::mpsc::Receiver<()>>,
    queued: VecDeque<Job>,
}
impl Lane {
    fn new(
        job: Job,
        task: Option<OperationTask<DiskSignature, Problem>>,
        finished: Option<std::sync::mpsc::Receiver<()>>,
    ) -> Self {
        Self {
            job,
            task,
            finished,
            queued: VecDeque::new(),
        }
    }
}
#[derive(Default)]
pub struct Writes {
    lanes: HashMap<PathBuf, Lane>,
    ready: VecDeque<Answer>,
    /// Rung whenever a save has ended.
    wake: crate::wake::Wake,
    /// What finishes the saves a closed window leaves, waited for once every window is gone.
    workers: Option<RunWorkers>,
    #[cfg(test)]
    pub manual: bool,
}
impl Writes {
    pub fn new(wake: crate::wake::Wake, workers: Option<&RunWorkers>) -> Self {
        let mut writes = Self::default();
        writes.wake = wake;
        writes.workers = workers.cloned();
        writes
    }
    pub fn busy(&self) -> bool {
        !self.lanes.is_empty() || !self.ready.is_empty()
    }
    pub fn has_tab(&self, id: &str) -> bool {
        self.lanes
            .values()
            .any(|lane| lane.job.id == id || lane.queued.iter().any(|job| job.id == id))
    }
    fn start(&mut self, job: Job) {
        #[cfg(test)]
        if self.manual {
            self.lanes
                .insert(job.path.clone(), Lane::new(job, None, None));
            return;
        }
        let working = job.clone();
        let (finished, completion) = std::sync::mpsc::channel();
        let ring = self.wake.ringer();
        match OperationTask::start_typed(
            move || working.execute(),
            move || {
                let _ = finished.send(());
                ring();
            },
        ) {
            Ok(task) => {
                self.lanes.insert(
                    job.path.clone(),
                    Lane::new(job, Some(task), Some(completion)),
                );
            }
            Err(error) => self.ready.push_back(job.answer(Err(error))),
        }
    }
    pub fn submit(&mut self, job: Job) {
        if let Some(lane) = self.lanes.get_mut(&job.path) {
            if let Some(position) = lane.queued.iter().position(|waiting| waiting.id == job.id) {
                lane.queued.remove(position);
            }
            lane.queued.push_back(job);
        } else {
            self.start(job);
        }
    }
    pub fn take(&mut self) -> Option<Answer> {
        if let Some(answer) = self.ready.pop_front() {
            return Some(answer);
        }
        let (path, result) = self.lanes.iter().find_map(|(path, lane)| {
            lane.task
                .as_ref()
                .and_then(OperationTask::poll)
                .map(|result| (path.clone(), result))
        })?;
        Some(self.completed(&path, result))
    }
    fn completed(
        &mut self,
        path: &std::path::Path,
        result: Result<DiskSignature, Problem>,
    ) -> Answer {
        let mut lane = self
            .lanes
            .remove(path)
            .expect("a completed destination lane");
        promote(&mut lane.queued, &lane.job, result.as_ref().ok());
        if let Some(queued) = lane.queued.pop_front() {
            self.start(queued);
        }
        for queued in lane.queued {
            self.submit(queued);
        }
        lane.job.answer(result)
    }
    #[cfg(test)]
    pub fn complete(&mut self, path: &std::path::Path) -> Option<Answer> {
        let result = self.lanes.get(path)?.job.execute();
        Some(self.completed(path, result))
    }
    #[cfg(test)]
    pub fn job_for_test(&self, path: &std::path::Path) -> Option<&Job> {
        self.lanes.get(path).map(|lane| &lane.job)
    }
    #[cfg(test)]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.lanes.keys().cloned().collect()
    }
}
/// A destination's saves a closing window leaves behind. Dropping it finishes them, in order and
/// keeping the claim on the tabs they come from, so only a worker drops it.
struct Unfinished(Option<Lane>);
impl Drop for Unfinished {
    fn drop(&mut self) {
        let Some(mut lane) = self.0.take() else {
            return;
        };
        if let Some(finished) = lane.finished.take() {
            // OperationTask sends this on completion or unwind.
            let _ = finished.recv();
        }
        let mut written = match lane.task.as_ref() {
            Some(task) => task.poll().and_then(Result::ok),
            None => lane.job.execute().ok(),
        };
        let mut previous = lane.job;
        loop {
            promote(&mut lane.queued, &previous, written.as_ref());
            let Some(next) = lane.queued.pop_front() else {
                break;
            };
            written = next.execute().ok();
            previous = next;
        }
    }
}
impl Drop for Writes {
    fn drop(&mut self) {
        for (_, lane) in std::mem::take(&mut self.lanes) {
            let unfinished = Arc::new(Mutex::new(Some(Unfinished(Some(lane)))));
            let take = |from: &Mutex<Option<Unfinished>>| {
                from.lock().unwrap_or_else(PoisonError::into_inner).take()
            };
            let handed = unfinished.clone();
            let started = self.workers.as_ref().is_some_and(|workers| {
                workers
                    .spawn("notepad-save-cleanup", move || drop(take(&handed)))
                    .is_ok()
            });
            if !started {
                // The process's own cleanup worker never holds up a window either.
                owned_work::retire(take(&unfinished));
            }
        }
    }
}

pub(crate) fn observed(path: &std::path::Path) -> Option<DiskSignature> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    metadata.is_file().then(|| metadata_signature(&metadata))
}
fn metadata_signature(metadata: &std::fs::Metadata) -> DiskSignature {
    DiskSignature {
        len: metadata.len(),
        ..DiskSignature::of_metadata(&[], metadata)
    }
}
pub(crate) fn check_expected(
    file: Option<&std::fs::File>,
    expected: Expected,
) -> Result<(), Problem> {
    let metadata = file
        .map(std::fs::File::metadata)
        .transpose()
        .map_err(|error| Problem::Failed(error.to_string().into()))?;
    let matches = match (expected, metadata.as_ref()) {
        (Expected::Any, _) | (Expected::Missing, None) => true,
        (Expected::Known(known), Some(metadata)) => {
            if !known.matches_file(metadata) {
                false
            } else if known.object.is_some() {
                true
            } else {
                // Older records lack file-version identity; validate bytes rather than trusting
                // size/mtime.
                let mut read = file
                    .expect("metadata belongs to a file")
                    .try_clone()
                    .map_err(|error| Problem::Failed(error.to_string().into()))?;
                use std::io::{Seek, SeekFrom};
                read.seek(SeekFrom::Start(0))
                    .map_err(|error| Problem::Failed(error.to_string().into()))?;
                let (bytes, _) = seeddesk_app_storage::saved::read_regular_file_versioned(read)
                    .map_err(|why| Problem::Failed(why.to_string().into()))?;
                crate::document::hash_bytes(&bytes) == known.hash
            }
        }
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(Problem::Changed(metadata.as_ref().map(metadata_signature)))
    }
}

/// Validate published inode before returning metadata so a later writer's stats are never paired
/// with our bytes.
pub(crate) fn verified_written(
    mut file: std::fs::File,
    expected: &[u8],
) -> Result<DiskSignature, Problem> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))
        .map_err(|error| Problem::Failed(error.to_string().into()))?;
    let (bytes, metadata) = seeddesk_app_storage::saved::read_regular_file_versioned(file)
        .map_err(|why| Problem::Failed(why.to_string().into()))?;
    if bytes != expected {
        return Err(Problem::Changed(Some(DiskSignature::of_metadata(
            &bytes, &metadata,
        ))));
    }
    Ok(DiskSignature::of_metadata(&bytes, &metadata))
}
