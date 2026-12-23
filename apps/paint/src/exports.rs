//! JPEG copies being written. What is written is the picture as it was when the export was asked
//! for; encoding and atomic file publication happen away from the window, one file after another.
use crate::{
    formats,
    image::Image,
    messages::{self, Notice},
    work::Lane,
};
use seeddesk_app_documents::document::save_order::{Intent, Owner, Publication, Service, Status};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Write,
    path::{Path, PathBuf},
};

/// Which version of the document a copy was taken of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub context: u64,
    pub revision: u64,
}

/// How a picture is made into a JPEG: from 1 to 100, and the colour that shows where the picture
/// itself lets it through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding {
    pub quality: u8,
    pub background: [u8; 3],
}

#[derive(Clone)]
struct Job {
    id: u64,
    path: PathBuf,
    image: Image,
    encoding: Encoding,
    source: Source,
    owner: Owner,
    intent: Intent,
    publication: Publication,
}
/// Every export that was started yields an outcome, whatever was asked for since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub id: u64,
    pub path: PathBuf,
    pub result: Result<(), Notice>,
}
/// A copy that was not written, with all there is to know to try it again but the pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub id: u64,
    pub path: PathBuf,
    pub reason: Notice,
    pub encoding: Encoding,
    pub source: Source,
    /// Whether a retry may replace what stands at `path`, as the first try.
    pub publication: Publication,
    reported: bool,
}
pub struct Exports {
    lane: Lane<Job, Result<(), Notice>>,
    /// What is to be written after the one being written now, at most one for each file.
    waiting: VecDeque<Job>,
    id: u64,
    failures: BTreeMap<PathBuf, Failure>,
    completed: BTreeMap<PathBuf, Outcome>,
    order: Service,
}
fn write(job: Job) -> Result<(), Notice> {
    let admission = job
        .owner
        .admit(&job.path, job.intent)
        .map_err(write_error)?;
    let bytes = formats::encode_jpeg(&job.image, job.encoding)?;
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
            waiting: VecDeque::new(),
            id: 0,
            failures: BTreeMap::new(),
            completed: BTreeMap::new(),
            #[cfg(not(test))]
            order: Service::session(),
            #[cfg(test)]
            order: test_order(),
        }
    }
}
impl Exports {
    /// Write `image` to `path`, where [`Publication::New`] only creates the file: the person chose
    /// the name because nothing stood there. A copy still waiting to be written to the same file
    /// gives way to this one; the ones to other files are written all the same.
    pub fn submit(
        &mut self,
        image: Image,
        path: PathBuf,
        encoding: Encoding,
        source: Source,
        publication: Publication,
    ) {
        self.id = self.id.wrapping_add(1);
        // Saving is ordered among all windows by a lease this process has to hold first. An export
        // refused for want of it is said at once and never written later on its own.
        let refusal = match self.order.status() {
            Status::Ready(owner) => {
                let job = Job {
                    id: self.id,
                    path,
                    image,
                    encoding,
                    source,
                    owner,
                    intent: Intent::capture(),
                    publication,
                };
                if self.lane.busy() {
                    self.waiting.retain(|waiting| waiting.path != job.path);
                    self.waiting.push_back(job);
                } else {
                    self.lane.submit(job);
                }
                return;
            }
            Status::Preparing => {
                messages::plain("Saving is being prepared. Try exporting again in a moment.")
            }
            Status::Unavailable(reason) => {
                self.order.retry();
                messages::detail(
                    "Saving could not be prepared. Try exporting again.",
                    &[],
                    reason,
                )
            }
        };
        self.remember_failure(Failure {
            id: self.id,
            path,
            reason: refusal,
            encoding,
            source,
            publication,
            reported: false,
        });
    }
    pub fn busy(&self) -> bool {
        self.lane.busy() || !self.waiting.is_empty()
    }

    /// The file being written now.
    pub fn writing(&self) -> Option<&Path> {
        self.lane.active().map(|job| job.path.as_path())
    }

    pub fn wake_with(&mut self, wake: &crate::work::Wake) {
        self.lane.wake_with(wake);
    }
    /// How the latest finished export to each file went. No pixels are kept.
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
    fn remember_failure(&mut self, failure: Failure) {
        let newer = |known: &Failure| known.id > failure.id;
        if !self.failures.get(&failure.path).is_some_and(newer) {
            self.failures.insert(failure.path.clone(), failure);
        }
    }
    /// Take in what was written, and go on to the next. A failure is kept until its own file is
    /// written or the person dismisses it, whatever becomes of the other files.
    pub fn poll(&mut self) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        while let Some((job, result)) = self.lane.poll() {
            let result = result.and_then(|result| result);
            // An export that created its free name makes it this window's own
            // file: exports to it asked for meanwhile replace it, as the save
            // lane's do, rather than fail against their predecessor.
            if job.publication == Publication::New && result.is_ok() {
                for waiting in &mut self.waiting {
                    if waiting.path == job.path {
                        waiting.publication = Publication::Replace;
                    }
                }
            }
            if let Some(next) = self.waiting.pop_front() {
                self.lane.submit(next);
            }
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
                Err(reason) => self.remember_failure(Failure {
                    id: job.id,
                    path: job.path.clone(),
                    reason: reason.clone(),
                    encoding: job.encoding,
                    source: job.source,
                    publication: job.publication,
                    reported: false,
                }),
            }
            let outcome = Outcome {
                id: job.id,
                path: job.path,
                result,
            };
            // Copies to one file are written in the order they were asked for.
            self.completed.insert(outcome.path.clone(), outcome.clone());
            outcomes.push(outcome);
        }
        outcomes
    }
    /// Whether the latest finished export to `path` wrote it.
    #[cfg(test)]
    pub(crate) fn wrote(&self, path: &Path) -> bool {
        self.completed
            .get(path)
            .is_some_and(|outcome| outcome.result.is_ok())
    }
    #[cfg(test)]
    pub(crate) fn withhold_for_test(&mut self) -> HeldExports {
        let held: HeldExports = Default::default();
        let captured = held.clone();
        self.lane.executor = Some(Box::new(move |job| {
            let (send, receive) = std::sync::mpsc::channel();
            captured.borrow_mut().push((job.path, send));
            receive
        }));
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
    use crate::test_support::{hold_work, publish_external, BLUE, RED};
    use seeddesk_app_storage::test_support::Directory;

    const SOURCE: Source = Source {
        context: 1,
        revision: 1,
    };
    const PLAIN: Encoding = Encoding {
        quality: 85,
        background: [255; 3],
    };

    fn exports(directory: &Directory) -> Exports {
        Exports {
            order: Service::from_owner(Owner::open(&directory.join("order")).unwrap()),
            ..Default::default()
        }
    }

    fn export(exports: &mut Exports, path: &Path, colour: u32, publication: Publication) {
        let image = Image::new(8, 8, colour).unwrap();
        exports.submit(image, path.to_owned(), PLAIN, SOURCE, publication);
    }

    /// Have the worker carry out the request it was handed first.
    fn run(held: &std::cell::RefCell<Vec<(Job, ExportReply)>>) {
        let (job, reply) = held.borrow_mut().remove(0);
        reply.send(write(job)).unwrap();
    }

    fn is_jpeg(path: &Path) -> bool {
        std::fs::read(path).is_ok_and(|bytes| bytes.starts_with(&[0xff, 0xd8, 0xff]))
    }

    #[test]
    fn export_startup_failure_requires_another_explicit_request_after_readiness() {
        let directory = Directory::new("paint-jpeg-save-preparation");
        let path = directory.join("picture.jpg");
        let (service, script) = Service::script_for_test();
        let mut exports = Exports {
            order: service.clone(),
            ..Default::default()
        };
        export(&mut exports, &path, RED, Publication::New);
        assert!(!exports.busy());
        let refused = exports.take_failure_notice().expect("it is said at once");
        assert_eq!(
            (refused.encoding, refused.source, refused.publication),
            (PLAIN, SOURCE, Publication::New),
            "all a retry needs is kept"
        );
        script
            .take_preparation()
            .unwrap()
            .finish(Err("unavailable".into()));
        export(&mut exports, &path, RED, Publication::New);
        assert!(matches!(service.status(), Status::Preparing));
        script
            .take_preparation()
            .unwrap()
            .finish(Ok(Owner::open(&directory.join("order")).unwrap()));
        assert!(exports.poll().is_empty());
        assert!(!path.exists());
        assert!(!exports.busy());
        export(&mut exports, &path, RED, Publication::New);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(is_jpeg(&path));
        assert_eq!(
            exports.failures().count(),
            0,
            "real same-destination success settles prior preparation failures"
        );
    }

    #[test]
    fn exports_waiting_behind_the_one_that_created_their_free_name_replace_it() {
        let directory = Directory::new("paint-export-after-create");
        let mut exports = exports(&directory);
        let held = hold_work(&mut exports.lane);

        let queued = directory.join("queued.jpg");
        let other = directory.join("other.jpg");
        export(&mut exports, &queued, RED, Publication::New);
        export(&mut exports, &other, RED, Publication::New);
        export(&mut exports, &queued, RED, Publication::New);
        assert_eq!(held.borrow().len(), 1);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert_eq!(
            held.borrow()[0].0.publication,
            Publication::New,
            "the other file's name is still only created"
        );
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert_eq!(held.borrow()[0].0.publication, Publication::Replace);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert_eq!(exports.failures().count(), 0);

        // An export whose predecessor failed still only creates the name.
        let theirs = directory.join("theirs.jpg");
        export(&mut exports, &theirs, RED, Publication::New);
        export(&mut exports, &theirs, RED, Publication::New);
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
        let mut exports = exports(&directory);
        let free = directory.join("picture.jpg");
        // Something appears there after File Explorer found the name free.
        directory.write("picture.jpg", b"theirs");
        export(&mut exports, &free, RED, Publication::New);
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
        export(&mut exports, &link, RED, Publication::Replace);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(is_jpeg(&real));
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_waiting_export_keeps_its_place_when_another_window_saves_the_file_first() {
        let directory = Directory::new("paint-waiting-export-order");
        let path = directory.join("picture.jpg");
        let mut exports = exports(&directory);
        let held = hold_work(&mut exports.lane);
        export(&mut exports, &path, BLUE, Publication::Replace);
        let another_window = Owner::open(&directory.join("order")).unwrap();
        publish_external(&another_window, &path, b"newer native write");
        run(&held);
        let outcomes = exports.poll();
        assert!(outcomes[0]
            .result
            .as_ref()
            .unwrap_err()
            .contains("newer save"));
        assert_eq!(std::fs::read(&path).unwrap(), b"newer native write");
        assert_eq!(exports.failures().count(), 1);
        // Asked for again, it is the newer of the two.
        export(&mut exports, &path, BLUE, Publication::Replace);
        run(&held);
        assert_eq!(exports.poll()[0].result, Ok(()));
        assert!(is_jpeg(&path));
        assert!(!exports.busy());
    }

    #[test]
    fn export_is_jpeg_over_the_background_and_never_mutates_source() {
        let directory = Directory::new("paint-jpeg-export");
        for (name, background, shown) in [
            ("white.jpg", [255; 3], crate::image::WHITE),
            ("black.jpg", [0; 3], 0xff00_0000),
        ] {
            let path = directory.join(name);
            let image = Image::new(3, 2, 0x0000_00ff).unwrap();
            let source = image.clone();
            let mut exports = exports(&directory);
            let encoding = Encoding {
                background,
                ..PLAIN
            };
            exports.submit(
                image.clone(),
                path.clone(),
                encoding,
                SOURCE,
                Publication::New,
            );
            assert!(exports.busy());
            assert_eq!(exports.poll().len(), 1);
            assert!(exports.wrote(&path));
            assert!(is_jpeg(&path));
            let decoded = formats::read(&path).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (3, 2));
            assert_eq!(decoded.pixel(0, 0), shown);
            assert_eq!(image, source);
        }
    }

    #[test]
    fn exports_to_different_files_are_all_written_and_only_the_same_file_gives_way() {
        let directory = Directory::new("paint-export-queue");
        let mut exports = exports(&directory);
        let held = hold_work(&mut exports.lane);
        let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| directory.join(name));
        export(&mut exports, &a, RED, Publication::Replace);
        export(&mut exports, &b, RED, Publication::Replace);
        export(&mut exports, &c, RED, Publication::Replace);
        export(&mut exports, &b, BLUE, Publication::Replace);
        assert_eq!(held.borrow().len(), 1, "one file is written at a time");
        let mut written = Vec::new();
        while exports.busy() {
            assert_eq!(exports.writing(), Some(held.borrow()[0].0.path.as_path()));
            run(&held);
            written.extend(exports.poll().into_iter().map(|outcome| outcome.path));
        }
        assert_eq!(written, [a.clone(), c.clone(), b.clone()]);
        assert!([&a, &b, &c].into_iter().all(|path| exports.wrote(path)));
        assert_eq!(exports.writing(), None);
        let blue = formats::read(&b).unwrap().pixel(4, 4);
        assert!(blue & 0xff > 0xf0, "the picture asked for last: {blue:#x}");
    }

    #[test]
    fn a_refused_export_leaves_those_waiting_for_other_files_alone() {
        let directory = Directory::new("paint-export-refusal");
        let mut exports = exports(&directory);
        let held = hold_work(&mut exports.lane);
        let [a, b, refused] = ["a.jpg", "b.jpg", "refused.jpg"].map(|name| directory.join(name));
        export(&mut exports, &a, RED, Publication::New);
        export(&mut exports, &b, RED, Publication::New);
        let ready = std::mem::replace(&mut exports.order, Service::script_for_test().0);
        export(&mut exports, &refused, RED, Publication::New);
        exports.order = ready;
        assert_eq!(exports.failures().next().unwrap().path, refused);
        for path in [&a, &b] {
            run(&held);
            assert_eq!(exports.poll()[0].path, *path);
            assert!(exports.wrote(path));
        }
        assert!(!exports.busy() && !refused.exists());
        assert_eq!(exports.failures().count(), 1);
    }
}
