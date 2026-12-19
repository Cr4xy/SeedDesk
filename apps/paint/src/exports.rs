//! Explicit JPEG export. The immutable input is captured by the command;
//! encoding and atomic file publication happen away from the window.
use crate::{
    formats,
    image::Image,
    messages::{self, Notice},
    work::Lane,
};
use seeddesk_app_documents::document::save_order::{Intent, Owner, Publication, Service, Status};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

/// The exact committed picture version supplied by the app at admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub context: u64,
    pub revision: u64,
}
#[derive(Clone)]
struct Job {
    id: u64,
    path: PathBuf,
    image: Image,
    quality: u8,
    source: Source,
    owner: Owner,
    intent: Intent,
    publication: Publication,
}
struct Prepared {
    id: u64,
    path: PathBuf,
    owner: Owner,
    intent: Intent,
    publication: Publication,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Pending(PathBuf),
    Written(PathBuf),
    Failed(PathBuf, Notice),
}
/// Every started export yields an outcome, including a superseded view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub id: u64,
    pub path: PathBuf,
    pub result: Result<(), Notice>,
}
/// Terminal failure metadata stays actionable without retaining pixel copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub id: u64,
    pub path: PathBuf,
    pub reason: Notice,
    pub quality: u8,
    pub source: Option<Source>,
    /// Whether a retry may replace what stands at `path`, as the first try.
    pub publication: Publication,
    reported: bool,
}
pub struct Exports {
    lane: Lane<Job, Result<(), Notice>>,
    id: u64,
    pub state: State,
    failures: BTreeMap<PathBuf, Failure>,
    completed: BTreeMap<PathBuf, Outcome>,
    deferred: Option<Prepared>,
    order: Service,
    /// Never-started waiting intents coalesced by newer explicit requests.
    pub superseded_pending: u64,
}
fn write(job: Job) -> Result<(), Notice> {
    let admission = job
        .owner
        .admit(&job.path, job.intent)
        .map_err(write_error)?;
    let bytes = formats::encode_jpeg(&job.image, job.quality)?;
    let mut stage = seeddesk_atomic_file::Replacing::create_exact(admission.destination())
        .map_err(write_error)?;
    stage.write_all(&bytes).map_err(write_error)?;
    if admission
        .publish_as(stage, job.publication)
        .map_err(write_error)?
    {
        Ok(())
    } else {
        Err(messages::plain(
            "A newer save to this file took its place. Export again if you want to replace it.",
        ))
    }
}
fn write_error(error: std::io::Error) -> Notice {
    messages::detail(
        "The picture file could not be written.",
        &[],
        error.to_string(),
    )
}
impl Default for Exports {
    fn default() -> Self {
        Self {
            lane: Lane::new(write),
            id: 0,
            state: State::Idle,
            failures: BTreeMap::new(),
            completed: BTreeMap::new(),
            deferred: None,
            #[cfg(not(test))]
            order: Service::session(),
            #[cfg(test)]
            order: test_order(),
            superseded_pending: 0,
        }
    }
}
impl Exports {
    pub fn waiting(&mut self, path: PathBuf) -> bool {
        self.waiting_as(path, Publication::Replace)
    }
    /// Capture the export's intent for `path`, which [`Publication::New`]
    /// only creates: the person chose it because nothing stood there.
    pub fn waiting_as(&mut self, path: PathBuf, publication: Publication) -> bool {
        // Capture no intent until the shared process lease exists. A refused
        // startup request is reported immediately and never replayed later.
        let owner = match self.order.status() {
            Status::Ready(owner) => owner,
            Status::Preparing => {
                self.fail_as(
                    path,
                    publication,
                    messages::plain("Saving is being prepared. Try exporting again in a moment."),
                );
                return false;
            }
            Status::Unavailable(reason) => {
                self.order.retry();
                self.fail_as(
                    path,
                    publication,
                    messages::detail(
                        "Saving could not be prepared. Try exporting again.",
                        &[],
                        reason,
                    ),
                );
                return false;
            }
        };
        let intent = Intent::capture();
        if self.deferred.take().is_some() {
            self.superseded_pending += 1;
        }
        if self.lane.take_pending().is_some() {
            self.superseded_pending += 1;
        }
        self.id = self.id.wrapping_add(1);
        self.state = State::Pending(path.clone());
        self.deferred = Some(Prepared {
            id: self.id,
            path,
            owner,
            intent,
            publication,
        });
        true
    }
    /// A continuation may materialize this already admitted request, but must
    /// never create another request after its original was cancelled/replaced.
    pub fn prepared_for(&self, path: &Path) -> bool {
        self.deferred
            .as_ref()
            .is_some_and(|prepared| prepared.path == path)
    }
    pub fn submit(&mut self, image: Image, path: PathBuf, quality: u8, source: Source) {
        if !self.prepared_for(&path) && !self.waiting(path.clone()) {
            return;
        }
        let prepared = self.deferred.take().expect("prepared export intent");
        self.lane.submit(Job {
            id: prepared.id,
            image,
            path,
            quality: quality.clamp(1, 100),
            source,
            owner: prepared.owner,
            intent: prepared.intent,
            publication: prepared.publication,
        });
    }
    /// A request that could not go on fails; a retry keeps its publication.
    pub fn fail(&mut self, path: PathBuf, reason: Notice) {
        let publication = self
            .deferred
            .as_ref()
            .filter(|prepared| prepared.path == path)
            .map_or(Publication::Replace, |prepared| prepared.publication);
        self.fail_as(path, publication, reason);
    }
    fn fail_as(&mut self, path: PathBuf, publication: Publication, reason: Notice) {
        self.id = self.id.wrapping_add(1);
        self.state = State::Failed(path.clone(), reason.clone());
        self.remember_failure(self.id, path, reason, 85, None, publication);
        self.deferred = None;
        if self.lane.take_pending().is_some() {
            self.superseded_pending += 1;
        }
    }
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Pending(_)) || self.lane.busy()
    }
    /// Final outcomes for each admitted destination, independent of which
    /// request the current control is showing. No image data is retained.
    pub fn outcomes(&self) -> impl Iterator<Item = &Outcome> {
        self.completed.values()
    }
    pub fn failures(&self) -> impl Iterator<Item = &Failure> {
        self.failures.values()
    }
    /// Bind a deliberate dismissal to the exact failure row that was shown.
    pub fn acknowledge_failure(&mut self, id: u64) -> bool {
        let path = self
            .failures
            .values()
            .find(|failure| failure.id == id)
            .map(|failure| failure.path.clone());
        path.and_then(|path| self.failures.remove(&path)).is_some()
    }
    pub fn take_failure_notice(&mut self) -> Option<Failure> {
        let failure = self
            .failures
            .values_mut()
            .find(|failure| !failure.reported)?;
        failure.reported = true;
        Some(failure.clone())
    }
    fn remember_failure(
        &mut self,
        id: u64,
        path: PathBuf,
        reason: Notice,
        quality: u8,
        source: Option<Source>,
        publication: Publication,
    ) {
        if self
            .failures
            .get(&path)
            .is_some_and(|failure| failure.id > id)
        {
            return;
        }
        self.failures.insert(
            path.clone(),
            Failure {
                id,
                path,
                reason,
                quality,
                source,
                publication,
                reported: false,
            },
        );
    }
    /// Drain all started work. The latest control state and the per-destination
    /// failure records are separate; a successful newer destination cannot
    /// hide a failed earlier write.
    pub fn poll(&mut self) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        // An export that created its free name makes it this window's own
        // file: exports to it captured meanwhile replace it, as the save
        // lane's do, rather than fail against their predecessor.
        let created = |job: &Job, result: &Result<Result<(), Notice>, Notice>| {
            job.publication == Publication::New && matches!(result, Ok(Ok(())))
        };
        while let Some((job, result)) = self.lane.poll_with(|finished, result, next| {
            if created(finished, result) && next.path == finished.path {
                next.publication = Publication::Replace;
            }
        }) {
            if created(&job, &result) {
                if let Some(deferred) = self
                    .deferred
                    .as_mut()
                    .filter(|deferred| deferred.path == job.path)
                {
                    deferred.publication = Publication::Replace;
                }
            }
            let result = result.and_then(|result| result);
            match &result {
                Ok(()) => {
                    if self
                        .failures
                        .get(&job.path)
                        .is_some_and(|failure| failure.id < job.id)
                    {
                        self.failures.remove(&job.path);
                    }
                }
                Err(reason) => self.remember_failure(
                    job.id,
                    job.path.clone(),
                    reason.clone(),
                    job.quality,
                    Some(job.source),
                    job.publication,
                ),
            }
            if job.id == self.id {
                self.state = match &result {
                    Ok(()) => State::Written(job.path.clone()),
                    Err(reason) => State::Failed(job.path.clone(), reason.clone()),
                };
            }
            let outcome = Outcome {
                id: job.id,
                path: job.path,
                result,
            };
            if !self
                .completed
                .get(&outcome.path)
                .is_some_and(|old| old.id > outcome.id)
            {
                self.completed.insert(outcome.path.clone(), outcome.clone());
            }
            outcomes.push(outcome);
        }
        outcomes
    }
    #[cfg(test)]
    pub(crate) fn withhold_for_test(&mut self) -> HeldExports {
        let held: HeldExports = Default::default();
        let captured = held.clone();
        self.lane.executor = Box::new(move |job| {
            let (send, receive) = std::sync::mpsc::channel();
            captured.borrow_mut().push((job.path, send));
            receive
        });
        held
    }
}
#[cfg(test)]
fn test_order() -> Service {
    // The test runtime owns and removes this process's scratch directory.
    // Fixtures need no racing initialization worker or environment mutation.
    static ORDER: std::sync::OnceLock<Service> = std::sync::OnceLock::new();
    ORDER
        .get_or_init(|| {
            Service::from_owner(
                Owner::open(&seeddesk_app_storage::test_support::scratch_root(
                    "paint-export-order",
                ))
                .unwrap(),
            )
        })
        .clone()
}
#[cfg(test)]
type ExportReply = std::sync::mpsc::Sender<Result<(), Notice>>;
#[cfg(test)]
type HeldExports = std::rc::Rc<std::cell::RefCell<Vec<(PathBuf, ExportReply)>>>;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{hold_work, publish_external};
    use seeddesk_app_storage::test_support::Directory;
    #[test]
    fn export_startup_failure_requires_another_explicit_request_after_readiness() {
        let directory = Directory::new("paint-jpeg-save-preparation");
        let path = directory.join("picture.jpg");
        let (service, script) = Service::script_for_test();
        let mut exports = Exports {
            order: service.clone(),
            ..Default::default()
        };
        assert!(!exports.waiting(path.clone()));
        assert!(!exports.busy());
        assert!(!exports.prepared_for(&path));
        script
            .take_preparation()
            .unwrap()
            .finish(Err("unavailable".into()));
        assert!(!exports.waiting(path.clone()));
        assert!(matches!(service.status(), Status::Preparing));
        script
            .take_preparation()
            .unwrap()
            .finish(Ok(Owner::open(&directory.join("order")).unwrap()));
        assert!(exports.poll().is_empty());
        assert!(!path.exists());
        assert!(!exports.busy());
        assert!(exports.waiting(path.clone()));
        exports.submit(
            Image::new(2, 2, crate::image::WHITE).unwrap(),
            path.clone(),
            85,
            Source {
                context: 1,
                revision: 1,
            },
        );
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(std::fs::read(&path)
            .unwrap()
            .starts_with(&[0xff, 0xd8, 0xff]));
        assert_eq!(
            exports.failures().count(),
            0,
            "real same-destination success settles prior preparation failures"
        );
    }
    #[test]
    fn exports_waiting_behind_the_one_that_created_their_free_name_replace_it() {
        let directory = Directory::new("paint-export-after-create");
        let owner = Owner::open(&directory.join("order")).unwrap();
        let mut exports = Exports {
            order: Service::from_owner(owner),
            ..Default::default()
        };
        let held = hold_work(&mut exports.lane);
        let run = |held: &std::cell::RefCell<Vec<(Job, ExportReply)>>| {
            let (job, reply) = held.borrow_mut().remove(0);
            reply.send(write(job)).unwrap();
        };
        let source = Source {
            context: 1,
            revision: 1,
        };
        let export = |exports: &mut Exports, path: &PathBuf| {
            assert!(exports.waiting_as(path.clone(), Publication::New));
            exports.submit(
                Image::new(2, 2, crate::image::WHITE).unwrap(),
                path.clone(),
                85,
                source,
            );
        };

        let queued = directory.join("queued.jpg");
        export(&mut exports, &queued);
        export(&mut exports, &queued);
        assert_eq!(held.borrow().len(), 1);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert_eq!(held.borrow()[0].0.publication, Publication::Replace);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));

        let deferred = directory.join("deferred.jpg");
        export(&mut exports, &deferred);
        assert!(exports.waiting_as(deferred.clone(), Publication::New));
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        exports.submit(
            Image::new(2, 2, crate::image::WHITE).unwrap(),
            deferred.clone(),
            85,
            source,
        );
        assert_eq!(held.borrow()[0].0.publication, Publication::Replace);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert_eq!(exports.failures().count(), 0);

        // An export whose predecessor failed still only creates the name.
        let theirs = directory.join("theirs.jpg");
        export(&mut exports, &theirs);
        export(&mut exports, &theirs);
        directory.write("theirs.jpg", b"theirs");
        run(&held);
        assert!(exports.poll()[0].result.is_err());
        assert_eq!(held.borrow()[0].0.publication, Publication::New);
        run(&held);
        assert!(exports.poll()[0].result.is_err());
        assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    }
    #[test]
    fn an_export_creates_a_free_name_only_and_writes_through_the_persons_own_link() {
        let directory = Directory::new("paint-exact-export");
        let owner = Owner::open(&directory.join("order")).unwrap();
        let mut exports = Exports {
            order: Service::from_owner(owner),
            ..Default::default()
        };
        let source = Source {
            context: 1,
            revision: 1,
        };
        let free = directory.join("picture.jpg");
        assert!(exports.waiting_as(free.clone(), Publication::New));
        // Something appears there after File Explorer found the name free.
        directory.write("picture.jpg", b"theirs");
        exports.submit(
            Image::new(2, 2, crate::image::WHITE).unwrap(),
            free.clone(),
            85,
            source,
        );
        let outcomes = exports.poll();
        assert!(outcomes[0].result.as_ref().unwrap_err().contains(
            &seeddesk_app_services::localization::format(
                "save.name_taken",
                &[("name", "picture.jpg")]
            )
        ));
        assert_eq!(std::fs::read(&free).unwrap(), b"theirs");
        assert_eq!(
            exports.failures().next().unwrap().publication,
            Publication::New
        );

        let real = directory.join("real.jpg");
        directory.write("real.jpg", b"old");
        let link = directory.join("link.jpg");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(exports.waiting(link.clone()));
        exports.submit(
            Image::new(2, 2, crate::image::WHITE).unwrap(),
            link.clone(),
            85,
            source,
        );
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(std::fs::read(&real)
            .unwrap()
            .starts_with(&[0xff, 0xd8, 0xff]));
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }
    #[test]
    fn a_deferred_export_keeps_its_intent_when_another_writer_finishes_first() {
        let directory = Directory::new("paint-deferred-export-order");
        let root = directory.join("order");
        let owner = Owner::open(&root).unwrap();
        let path = directory.join("picture.jpg");
        let mut exports = Exports {
            order: Service::from_owner(owner),
            ..Default::default()
        };
        assert!(exports.waiting(path.clone()));
        let another_window = Owner::open(&root).unwrap();
        publish_external(&another_window, &path, b"newer native write");
        // Materializing the earlier picture must not create a newer intent.
        exports.submit(
            Image::new(2, 2, 0xff00_00ff).unwrap(),
            path.clone(),
            85,
            Source {
                context: 1,
                revision: 1,
            },
        );
        let outcomes = exports.poll();
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0]
            .result
            .as_ref()
            .unwrap_err()
            .contains("newer save"));
        assert_eq!(std::fs::read(&path).unwrap(), b"newer native write");
        assert_eq!(exports.failures().count(), 1);
        assert!(!exports.busy());
    }
    #[test]
    fn another_explicit_export_to_the_same_path_is_a_new_intent() {
        let directory = Directory::new("paint-new-export-intent");
        let root = directory.join("order");
        let owner = Owner::open(&root).unwrap();
        let path = directory.join("picture.jpg");
        let mut exports = Exports {
            order: Service::from_owner(owner.clone()),
            ..Default::default()
        };
        assert!(exports.waiting(path.clone()));
        publish_external(&owner, &path, b"other writer");
        assert!(
            exports.waiting(path.clone()),
            "the user deliberately exports again"
        );
        exports.submit(
            Image::new(2, 2, 0xff00_00ff).unwrap(),
            path.clone(),
            85,
            Source {
                context: 1,
                revision: 1,
            },
        );
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(std::fs::read(path)
            .unwrap()
            .starts_with(&[0xff, 0xd8, 0xff]));
        assert_eq!(exports.superseded_pending, 1);
    }
    #[test]
    fn export_is_jpeg_with_white_alpha_and_never_mutates_source() {
        let directory = Directory::new("paint-jpeg-export");
        let path = directory.join("picture.jpg");
        let image = Image::new(3, 2, 0x0000_00ff).unwrap();
        let source = image.clone();
        let mut exports = Exports::default();
        exports.submit(
            image.clone(),
            path.clone(),
            85,
            Source {
                context: 1,
                revision: 2,
            },
        );
        assert!(exports.busy());
        assert_eq!(exports.poll().len(), 1);
        assert_eq!(exports.state, State::Written(path.clone()));
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]));
        let decoded = formats::read(&path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (3, 2));
        assert_eq!(decoded.pixel(0, 0), crate::image::WHITE);
        assert_eq!(image, source);
    }
    #[test]
    fn held_export_coalesces_requests_and_only_the_latest_receipt_sets_status() {
        let mut exports = Exports::default();
        let requests = hold_work(&mut exports.lane);
        let image = Image::new(2, 1, 0xff00_00ff).unwrap();
        for path in ["first.jpg", "second.jpg", "latest.jpg"] {
            exports.submit(
                image.clone(),
                path.into(),
                85,
                Source {
                    context: 1,
                    revision: 2,
                },
            );
        }
        assert_eq!(requests.borrow().len(), 1);
        requests.borrow_mut().remove(0).1.send(Ok(())).unwrap();
        let earlier = exports.poll();
        assert_eq!(earlier.len(), 1);
        assert_eq!(earlier[0].path, PathBuf::from("first.jpg"));
        assert_eq!(earlier[0].result, Ok(()));
        assert_eq!(exports.superseded_pending, 1);
        assert_eq!(requests.borrow()[0].0.path, PathBuf::from("latest.jpg"));
        requests
            .borrow_mut()
            .remove(0)
            .1
            .send(Err("controlled refusal".into()))
            .unwrap();
        assert_eq!(exports.poll().len(), 1);
        assert!(
            matches!(exports.state, State::Failed(ref path, _) if path == &PathBuf::from("latest.jpg"))
        );
        assert!(!exports.busy());
    }
}
