//! Short file lists run synchronously so the next key sees them; long lists run on a worker thread
//! with checked allocations (reporting OOM and worker-admission failures separately).
//! Each kind runs one job at a time with a single-slot latest-wins queue, retiring unwanted
//! payloads on the shared cleanup worker instead of dropping them on the window thread.

use std::path::PathBuf;

use seeddesk_app_file_browser::app::{
    Clip, DropPreparation, PastePreparation, PreparedDrop, PreparedPaste,
};
use seeddesk_app_file_browser::drag;
#[cfg(test)]
use seeddesk_app_file_browser::owned_work;
use seeddesk_app_file_browser::shell::calloop::channel;
use seeddesk_app_ui::clipboard::{
    ContentBytes, ContentRetirement, OutOfMemory, PrepareFailure, PreparedContent,
    SharedContentRetirement,
};

/// The most bytes of URIs that are still written or read at once, on the
/// window's thread: a few thousand ordinary paths.
const AT_ONCE_BYTES: usize = 256 * 1024;

pub(crate) enum Job {
    Copy(Clip),
    /// Encode the complete selected paths as plain text off the window thread.
    CopyPaths(Vec<PathBuf>),
    /// Encode an outgoing drag while its original held press is still live.
    Drag {
        generation: u64,
        drag: drag::Drag,
        icon: (i32, i32),
    },
    Paste {
        format: &'static str,
        content: ContentBytes,
        companions: Vec<(&'static str, ContentBytes)>,
        preparation: PastePreparation,
    },
    Drop {
        content: ContentBytes,
        preparation: DropPreparation,
    },
}

pub(crate) enum Done {
    Copied(Result<PreparedContent, PrepareFailure>),
    PathsCopied(Result<PreparedContent, PathCopyError>),
    Dragged {
        generation: u64,
        prepared: Result<Box<(drag::Drag, seeddesk_app_file_browser::shell::Drag)>, PrepareFailure>,
    },
    /// The files pasted and whether to move them; nothing when what was read
    /// is no list of files.
    Pasted(Result<Option<Box<PreparedPaste>>, OutOfMemory>),
    /// Every path dropped; nothing when any line of the list is not a file
    /// of this machine's.
    Dropped(Result<Option<Box<PreparedDrop>>, OutOfMemory>),
}

#[derive(Debug)]
pub(crate) enum PathCopyError {
    Path(drag::PathTextError),
    Prepare(PrepareFailure),
}

/// An answer still in the window's channel. Closing the window retires its
/// large result instead of dropping it while the event source is removed.
pub(crate) struct Answer(u64, Reply);

impl Answer {
    fn new(id: u64, done: Reply) -> Self {
        Self(id, done)
    }

    pub(crate) fn into_parts(self) -> (u64, Reply) {
        (self.0, self.1)
    }
}

/// One reservation follows a raw list through its job and eventual answer.
pub(crate) struct Retained<T: Send + 'static> {
    value: Option<T>,
    cleanup: Option<SharedContentRetirement>,
}

impl<T: Send + 'static> Retained<T> {
    pub(crate) fn new(value: T, cleanup: ContentRetirement) -> Self {
        Self::shared(value, cleanup.into_shared())
    }

    pub(crate) fn shared(value: T, cleanup: SharedContentRetirement) -> Self {
        Self {
            value: Some(value),
            cleanup: Some(cleanup),
        }
    }

    pub(crate) fn get(&self) -> &T {
        self.value.as_ref().expect("a retained file list")
    }

    pub(crate) fn into_parts(mut self) -> (T, SharedContentRetirement) {
        (
            self.value.take().expect("a retained file list"),
            self.cleanup.take().expect("file-list cleanup reserved"),
        )
    }

    pub(crate) fn map<U: Send + 'static>(self, change: impl FnOnce(T) -> U) -> Retained<U> {
        let (value, cleanup) = self.into_parts();
        Retained::shared(change(value), cleanup)
    }
}

impl<T: Send + 'static> Drop for Retained<T> {
    fn drop(&mut self) {
        if let Some(value) = self.value.take() {
            self.cleanup
                .take()
                .expect("file-list cleanup reserved")
                .retire(value);
        }
    }
}

pub(crate) enum Reply {
    Complete(Retained<Done>),
    Unavailable(Kind),
}

impl Reply {
    fn kind(&self) -> Kind {
        match self {
            Self::Complete(done) => done.get().kind(),
            Self::Unavailable(kind) => *kind,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Copy,
    Drag,
    Paste,
    Drop,
}

impl Kind {
    const fn lane(self) -> usize {
        match self {
            Self::Copy => 0,
            Self::Paste => 1,
            Self::Drop => 2,
            Self::Drag => 3,
        }
    }
}

impl Job {
    fn kind(&self) -> Kind {
        match self {
            Self::Copy(_) | Self::CopyPaths(_) => Kind::Copy,
            Self::Drag { .. } => Kind::Drag,
            Self::Paste { .. } => Kind::Paste,
            Self::Drop { .. } => Kind::Drop,
        }
    }

    /// Whether this is short enough to do at once. A path's byte is at most
    /// three in a URI, and counting stops as soon as a copy is long.
    fn short(&self) -> bool {
        match self {
            Self::Drag { .. } | Self::CopyPaths(_) => false,
            Self::Copy(clip) => {
                let mut length = 0_usize;
                clip.paths.iter().all(|path| {
                    length = length.saturating_add(path.as_os_str().len());
                    length <= AT_ONCE_BYTES / 3
                })
            }
            Self::Paste {
                content,
                companions,
                preparation,
                ..
            } => {
                preparation.inline()
                    && companions
                        .iter()
                        .fold(content.len(), |length, (_, companion)| {
                            length.saturating_add(companion.len())
                        })
                        <= AT_ONCE_BYTES
            }
            Self::Drop {
                content,
                preparation,
            } => preparation.inline() && content.len() <= AT_ONCE_BYTES,
        }
    }

    fn run(self) -> Done {
        match self {
            Self::Drag {
                generation,
                drag,
                icon: (width, height),
            } => {
                let prepared = drag
                    .try_payloads()
                    .map_err(|OutOfMemory| PrepareFailure::OutOfMemory)
                    .and_then(PreparedContent::prepare);
                Done::Dragged {
                    generation,
                    prepared: prepared.map(|prepared| {
                        let carrying = seeddesk_app_file_browser::shell::Drag::prepared(
                            prepared,
                            seeddesk_app_file_browser::shell::DndAction::Copy
                                | seeddesk_app_file_browser::shell::DndAction::Move,
                        )
                        .icon(width, height);
                        Box::new((drag, carrying))
                    }),
                }
            }
            Self::Copy(clip) => Done::Copied(
                drag::try_clipboard_payloads(&clip)
                    .map_err(|OutOfMemory| PrepareFailure::OutOfMemory)
                    .and_then(PreparedContent::prepare),
            ),
            Self::CopyPaths(paths) => Done::PathsCopied(prepare_path_copy(&paths)),
            Self::Paste {
                format,
                content,
                companions,
                preparation,
            } => Done::Pasted(
                read_paste(format, content, companions)
                    .map(|clip| clip.map(|clip| preparation.prepare(clip))),
            ),
            Self::Drop {
                content,
                preparation,
            } => Done::Dropped(
                content
                    .try_contiguous()
                    .and_then(|list| drag::try_all_paths_in_uri_list(&list))
                    .and_then(|paths| paths.map(|paths| preparation.prepare(paths)).transpose()),
            ),
        }
    }
}

fn prepare_path_copy(paths: &[PathBuf]) -> Result<PreparedContent, PathCopyError> {
    let text = drag::try_path_text(paths).map_err(PathCopyError::Path)?;
    if text.is_empty() {
        return Err(PathCopyError::Prepare(PrepareFailure::Unofferable));
    }
    let memory = |_| PathCopyError::Prepare(PrepareFailure::OutOfMemory);
    let mut payloads = Vec::new();
    payloads
        .try_reserve_exact(seeddesk_app_ui::clipboard::TYPES.len())
        .map_err(memory)?;
    for format in seeddesk_app_ui::clipboard::TYPES {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(text.len()).map_err(memory)?;
        bytes.extend_from_slice(text.as_bytes());
        payloads.push((format, bytes));
    }
    PreparedContent::prepare(payloads).map_err(PathCopyError::Prepare)
}

fn read_paste(
    format: &'static str,
    content: ContentBytes,
    companions: Vec<(&'static str, ContentBytes)>,
) -> Result<Option<Clip>, OutOfMemory> {
    let pasted = content.try_contiguous()?;
    let (mut marker, mut list) = (None, None);
    for (companion, read) in companions {
        match companion {
            drag::KDE_CUT_SELECTION => marker = Some(read.try_contiguous()?),
            drag::URI_LIST => list = Some(read.try_contiguous()?),
            _ => {}
        }
    }
    drag::try_pasted_files_with(format, &pasted, marker.as_deref(), list.as_deref())
}

impl Done {
    fn kind(&self) -> Kind {
        match self {
            Self::Copied(_) | Self::PathsCopied(_) => Kind::Copy,
            Self::Dragged { .. } => Kind::Drag,
            Self::Pasted(_) => Kind::Paste,
            Self::Dropped(_) => Kind::Drop,
        }
    }
}

#[derive(Default)]
struct Lane {
    running: Option<u64>,
    waiting: Option<(u64, Retained<Job>)>,
    wanted: Option<u64>,
}

pub(crate) struct FileLists {
    finished: channel::Sender<Answer>,
    next: u64,
    lanes: [Lane; 4],
    #[cfg(test)]
    held: Option<Vec<(u64, Retained<Job>)>>,
}

impl FileLists {
    pub(crate) fn new(finished: channel::Sender<Answer>) -> Self {
        Self {
            finished,
            next: 0,
            lanes: Default::default(),
            #[cfg(test)]
            held: None,
        }
    }

    /// Runs short jobs synchronously (`Some`) and long jobs on a worker thread (`None`, replying
    /// via [`FileLists::finished`]).
    /// Either way, this job's answer becomes the only one of its kind still wanted.
    pub(crate) fn run(&mut self, job: Retained<Job>) -> Option<Reply> {
        let kind = job.get().kind();
        if job.get().short() {
            self.forget(kind);
            return Some(Reply::Complete(job.map(Job::run)));
        }
        self.next = self
            .next
            .checked_add(1)
            .expect("file-list requests exhausted");
        let id = self.next;
        let lane = &mut self.lanes[kind.lane()];
        lane.wanted = Some(id);
        if lane.running.is_some() {
            if let Some((_, superseded)) = lane.waiting.replace((id, job)) {
                drop(superseded);
            }
        } else {
            lane.running = Some(id);
            self.start(id, job);
        }
        None
    }

    /// Want no answer of `kind` any more. A job still running finishes, and
    /// what it makes is retired unread; one waiting never starts.
    pub(crate) fn forget(&mut self, kind: Kind) {
        let lane = &mut self.lanes[kind.lane()];
        lane.wanted = None;
        if let Some((_, superseded)) = lane.waiting.take() {
            drop(superseded);
        }
    }

    pub(crate) fn awaits(&self, kind: Kind) -> bool {
        self.lanes[kind.lane()].wanted.is_some()
    }

    pub(crate) fn finished(&mut self, id: u64, done: Reply) -> Option<Reply> {
        let lane = &mut self.lanes[done.kind().lane()];
        let mut next = None;
        if lane.running == Some(id) {
            lane.running = None;
            if let Some((waiting, job)) = lane.waiting.take() {
                lane.running = Some(waiting);
                next = Some((waiting, job));
            }
        }
        let wanted = lane.wanted == Some(id);
        if wanted {
            lane.wanted = None;
        }
        if let Some((waiting, job)) = next {
            self.start(waiting, job);
        }
        if wanted {
            Some(done)
        } else {
            drop(done);
            None
        }
    }

    fn start(&mut self, id: u64, job: Retained<Job>) {
        #[cfg(test)]
        if let Some(held) = &mut self.held {
            held.push((id, job));
            return;
        }
        let kind = job.get().kind();
        let finished = self.finished.clone();
        // Keep ownership outside the spawn closure until the thread starts:
        // a failed spawn otherwise destroys the whole job on this thread.
        let queued = std::sync::Arc::new(std::sync::Mutex::new(Some(job)));
        let starting = std::sync::Arc::clone(&queued);
        let started = std::thread::Builder::new()
            .name("file-explorer-file-list".to_owned())
            .spawn(move || {
                let job = starting
                    .lock()
                    .expect("the file-list job")
                    .take()
                    .expect("a file-list job starts once");
                let _ = finished.send(Answer::new(id, Reply::Complete(job.map(Job::run))));
            });
        if let Err(error) = started {
            // Retained owns a live cleanup reservation acquired before the
            // raw list existed; neither cold startup failure falls back here.
            drop(queued);
            eprintln!("file-explorer: cannot start a thread for a list of files: {error}");
            let _ = self
                .finished
                .send(Answer::new(id, Reply::Unavailable(kind)));
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_for_test(&mut self) {
        self.held = Some(Vec::new());
    }

    #[cfg(test)]
    pub(crate) fn held_for_test(&self) -> usize {
        self.held.as_ref().map_or(0, Vec::len)
    }

    #[cfg(test)]
    pub(crate) fn release_for_test(&mut self) -> Option<(u64, Reply)> {
        let held = self.held.as_mut()?;
        if held.is_empty() {
            return None;
        }
        let (id, job) = held.remove(0);
        Some((id, Reply::Complete(job.map(Job::run))))
    }
}

impl Drop for FileLists {
    fn drop(&mut self) {
        for lane in &mut self.lanes {
            if let Some((_, job)) = lane.waiting.take() {
                drop(job);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_file_browser::app::{DropAction, WindowClipboard};
    use seeddesk_app_file_browser::drag::{COPIED_FILES, URI_LIST};
    use seeddesk_app_file_browser::shell::{self, test::TestWindow, Application as _, DndAction};
    use seeddesk_app_file_browser::test_support::Directory;

    #[test]
    fn copied_path_text_is_prepared_in_the_copy_lane_with_every_text_format() {
        let (finished, _) = channel::channel();
        let mut lists = FileLists::new(finished);
        lists.hold_for_test();
        let paths: Vec<_> = (0..1000)
            .map(|index| PathBuf::from(format!("/chosen/item-{index:05}")))
            .collect();
        let expected = drag::try_path_text(&paths).unwrap();
        let job = Job::CopyPaths(paths);
        assert!(
            !job.short(),
            "path text is always encoded off the window thread"
        );
        let cleanup = ContentRetirement::acquire().unwrap();
        assert!(lists.run(Retained::new(job, cleanup)).is_none());
        assert!(lists.awaits(Kind::Copy));
        let (id, answer) = lists.release_for_test().unwrap();
        let Some(Reply::Complete(answer)) = lists.finished(id, answer) else {
            panic!("the path copy is current");
        };
        let (Done::PathsCopied(Ok(prepared)), cleanup) = answer.into_parts() else {
            panic!("every selected path is encoded");
        };
        for format in seeddesk_app_ui::clipboard::TYPES {
            assert_eq!(prepared.payload(format), Some(expected.as_bytes()));
        }
        cleanup.retire(prepared);
    }

    #[test]
    fn copied_path_text_refuses_a_non_utf8_name_without_a_partial_offer() {
        use std::os::unix::ffi::OsStringExt;
        let paths = [
            PathBuf::from("/valid"),
            PathBuf::from(std::ffi::OsString::from_vec(b"/raw-\xff".to_vec())),
        ];
        assert!(matches!(prepare_path_copy(&paths),
            Err(PathCopyError::Path(drag::PathTextError::NotText(path))) if path == paths[1]));
    }

    #[test]
    fn copied_path_text_refuses_a_name_with_a_control_character() {
        for name in [
            "/tmp/two\nlines",
            "/tmp/tab\there",
            "/tmp/escape\u{1b}[2J",
            "/tmp/del\u{7f}",
        ] {
            let paths = [PathBuf::from("/valid"), PathBuf::from(name)];
            assert!(
                matches!(prepare_path_copy(&paths),
                    Err(PathCopyError::Path(drag::PathTextError::NotText(path))) if path == paths[1]),
                "{name:?}"
            );
        }
        let ordinary = [PathBuf::from("/tmp/Ünïcödé name.txt")];
        assert!(prepare_path_copy(&ordinary).is_ok());
    }

    fn long_list(lines: usize) -> Vec<u8> {
        let paths: Vec<PathBuf> = (0..lines)
            .map(|line| PathBuf::from(format!("/gone/{line:06}")))
            .collect();
        drag::uri_list(&paths).into_bytes()
    }

    fn drop_job(content: ContentBytes) -> Job {
        let mut app = seeddesk_app_file_browser::app::App::new(
            seeddesk_app_file_browser::text::Text::new().unwrap(),
            PathBuf::from("/destination"),
            PathBuf::from("/destination"),
        );
        let area = seeddesk_app_file_browser::layout::compute(&app).list.area;
        app.drag_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
        app.drag_action(DropAction::Copy);
        assert!(app.drop_began());
        Job::Drop {
            content,
            preparation: app.drop_preparation().unwrap(),
        }
    }

    /// A cut of thousands of files, longer than any bound a paste once had,
    /// under names that exist nowhere: the move a paste of it begins finds
    /// nothing to move.
    fn long_clip(scratch: &Directory, cut: bool) -> Clip {
        Clip {
            paths: (0..6000)
                .map(|index| scratch.join(format!("gone {index:05} {}", "x".repeat(160))))
                .collect(),
            cut,
        }
    }

    struct FileWork {
        requests: std::sync::mpsc::Receiver<crate::Request>,
        // Keep the actual router connected while this fixture holds its work.
        _original_commands: std::sync::mpsc::Sender<crate::Request>,
    }

    fn window(scratch: &Directory) -> (TestWindow<crate::Explorer>, FileWork) {
        holding_work(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(crate::TITLE, 720, 480),
            |desk, id| {
                crate::Explorer::fixture_open(desk, id, scratch.path.clone(), scratch.path.clone())
                    .unwrap()
            },
        ))
    }

    /// The window that answers another program's file question.
    fn answering_window(scratch: &Directory) -> (TestWindow<crate::Explorer>, FileWork) {
        let mut answering = crate::chooser_window::answering_for_test(&scratch.path);
        answering.resized(900, 640);
        holding_work(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 900, 640),
            |desk, id| {
                crate::Explorer::start(desk, id, crate::Browser::Answering(Box::new(answering)))
                    .unwrap()
            },
        ))
    }

    fn holding_work(
        mut window: TestWindow<crate::Explorer>,
    ) -> (TestWindow<crate::Explorer>, FileWork) {
        let (commands, requests) = std::sync::mpsc::channel();
        let original_commands = window.with(|explorer, _| {
            explorer.file_lists.hold_for_test();
            // Keep admitted file work pending, so its completion cannot race
            // the clipboard or drop receipt this test is observing.
            std::mem::replace(&mut explorer.commands, commands)
        });
        (
            window,
            FileWork {
                requests,
                _original_commands: original_commands,
            },
        )
    }

    /// Finish the real navigation check before releasing a held list. The
    /// ordinary worker reads this owned directory and returns its exact token.
    fn navigate(window: &mut TestWindow<crate::Explorer>, work: &FileWork, path: &std::path::Path) {
        window.with(|explorer, desk| {
            explorer.app.go(path);
            explorer.flush_requests(desk);
        });
        let request = work.requests.try_iter().find(|request| {
            matches!(request, crate::Request::InspectNavigation { path: checked, .. } if checked == path)
        }).expect("navigation asks its worker to inspect the new directory");
        let Ok(answer) = crate::worker::check_answer(request) else {
            panic!("the navigation inspection is a check");
        };
        let events = vec![answer];
        assert!(
            matches!(events.as_slice(), [crate::Event::NavigationInspected { path: checked, directory: Ok(true), .. }] if checked == path)
        );
        window.with(|explorer, desk| {
            for event in events {
                explorer.worker_event(desk, event);
            }
        });
        assert_eq!(window.app().app.directory, path);
    }

    fn release(window: &mut TestWindow<crate::Explorer>) {
        window.with(|explorer, desk| {
            let (id, done) = explorer
                .file_lists
                .release_for_test()
                .expect("a list on its way");
            explorer.file_list_done(desk, id, done);
        });
    }

    #[test]
    fn a_prepared_copy_path_menu_keeps_its_pointer_intent_through_encoding() {
        prepared_copy_path(window);
    }

    #[test]
    fn a_file_question_copies_a_prepared_path_from_its_menu_too() {
        prepared_copy_path(answering_window);
    }

    #[track_caller]
    fn prepared_copy_path(open: fn(&Directory) -> (TestWindow<crate::Explorer>, FileWork)) {
        use seeddesk_app_file_browser::listing_model::{Configuration, Handle, Query};
        use seeddesk_app_file_browser::listing_worker::{Replies, Reply as ListingReply, Response};
        let scratch = Directory::new("explorer-prepared-copy-path");
        scratch.write("alpha.txt", b"keep");
        scratch.write("omega.txt", b"keep");
        let source = scratch.path.clone();
        let prepared = std::thread::spawn(move || {
            Handle::read(
                &source,
                Query::default(),
                Configuration {
                    page_bytes: 256,
                    page_rows: 256,
                },
                None,
                &mut || false,
            )
            .unwrap()
            .window(0, &mut || false)
            .unwrap()
        })
        .join()
        .unwrap();
        let (mut window, work) = open(&scratch);
        window.with(|explorer, desk| {
            explorer.app.reload();
            let identity = explorer.app.listing_identity().unwrap();
            explorer.app.take_requests();
            let replies = Replies::default();
            replies.replace(Response {
                identity,
                result: Ok(ListingReply::Window(prepared)),
            });
            explorer.worker_event(desk, crate::Event::ListingReady(replies));
            explorer.app.key(
                seeddesk_app_file_browser::keys::Key::Character,
                seeddesk_ui::TextFieldModifiers {
                    control: true,
                    ..Default::default()
                },
                Some("a"),
            );
        });
        let row = seeddesk_app_file_browser::layout::compute(&window.app().app)
            .list
            .rows[0]
            .0;
        window
            .hover(row)
            .press(crate::BTN_RIGHT)
            .release(crate::BTN_RIGHT);
        let placed = seeddesk_app_file_browser::layout::compute(&window.app().app);
        let (area, ..) = placed
            .context_menu
            .as_ref()
            .unwrap()
            .choices()
            .into_iter()
            .find(|(_, action, _)| {
                *action == seeddesk_app_file_browser::app::ContextMenuAction::CopyPath
            })
            .unwrap();
        window.click_in(area);
        assert!(
            window.app().listing_copy.is_some(),
            "the menu release reserves its clipboard input"
        );
        loop {
            let mut ran = false;
            for request in work.requests.try_iter() {
                let crate::Request::Listing(slot) = request else {
                    continue;
                };
                let Some(command) = slot.take() else { continue };
                let replies = command.replies.clone();
                let response = std::thread::spawn(move || {
                    seeddesk_app_file_browser::listing_worker::execute(&command, &|| false).unwrap()
                })
                .join()
                .unwrap();
                replies.replace(response);
                window.with(|explorer, desk| {
                    explorer.worker_event(desk, crate::Event::ListingReady(replies))
                });
                ran = true;
            }
            if !ran {
                break;
            }
        }
        assert_eq!(window.app().file_lists.held_for_test(), 1);
        assert!(
            window.copied_text().is_none(),
            "encoding still belongs to the held worker"
        );
        release(&mut window);
        let expected =
            drag::try_path_text(&[scratch.join("alpha.txt"), scratch.join("omega.txt")]).unwrap();
        assert_eq!(window.copied_text().as_deref(), Some(expected.as_str()));
    }

    #[track_caller]
    fn choose_in_menu(
        window: &mut TestWindow<crate::Explorer>,
        at: seeddesk_app_file_browser::geom::Rect,
        action: seeddesk_app_file_browser::app::ContextMenuAction,
    ) {
        window
            .hover(at)
            .press(crate::BTN_RIGHT)
            .release(crate::BTN_RIGHT);
        let layout = seeddesk_app_file_browser::layout::compute(&window.app().app);
        let menu = layout.context_menu.expect("a menu");
        let area = menu
            .choices()
            .into_iter()
            .find(|(_, row, _)| *row == action)
            .expect("the row is offered")
            .0;
        window.click_in(area);
    }

    /// The whole way round through the real clipboard, by the pointer alone:
    /// cut or copy from an entry's menu, then paste from the folder's.
    #[test]
    fn menus_cut_copy_and_paste_through_the_desktop_clipboard_in_both_windows() {
        use seeddesk_app_file_browser::app::ContextMenuAction as Row;
        for open in [window, answering_window] {
            for (row, cut) in [(Row::Copy, false), (Row::Cut, true)] {
                let scratch = Directory::new("explorer-menu-clipboard");
                scratch.write("notes.txt", b"keep");
                let (mut window, work) = open(&scratch);
                window.with(|explorer, _| {
                    explorer.app.reload();
                    crate::finish_fixture_listing(&mut explorer.app);
                });
                let body = seeddesk_app_file_browser::layout::compute(&window.app().app).list;
                choose_in_menu(&mut window, body.rows[0].0, row);
                let clip = Clip {
                    paths: vec![scratch.join("notes.txt")],
                    cut,
                };
                for (format, bytes) in drag::clipboard_payloads(&clip) {
                    assert_eq!(window.copied(format), Some(bytes), "{format}");
                }

                let empty = seeddesk_app_file_browser::geom::Rect::new(
                    body.body.right() - 12,
                    body.body.bottom() - 12,
                    2,
                    2,
                );
                choose_in_menu(&mut window, empty, Row::Paste);
                window.settle_transfers();
                let asked = work
                    .requests
                    .try_iter()
                    .find_map(|request| match request {
                        crate::Request::FileOperation(operation) => Some(format!("{operation:?}")),
                        _ => None,
                    })
                    .expect("the paste asks for file work");
                assert!(asked.contains(if cut { "Move" } else { "Copy" }), "{asked}");
                assert!(asked.contains("notes.txt"), "{asked}");
            }
        }
    }

    #[test]
    fn a_mouses_side_buttons_go_back_and_forward_in_both_windows() {
        for open in [window, answering_window] {
            let scratch = Directory::new("explorer-side-buttons");
            let below = scratch.join("below");
            std::fs::create_dir(&below).unwrap();
            let (mut window, work) = open(&scratch);
            navigate(&mut window, &work, &below);
            let list = seeddesk_app_file_browser::layout::compute(&window.app().app)
                .list
                .area;
            window.hover(list);
            for (button, expected) in [
                (crate::BTN_SIDE, &scratch.path),
                (crate::BTN_EXTRA, &below),
                (crate::BTN_EXTRA, &below),
                (crate::BTN_SIDE, &scratch.path),
            ] {
                window.press(button).release(button);
                assert_eq!(window.app().app.directory, *expected);
            }
        }
    }

    /// Paste with an input that asked for it, as Ctrl+V in the list does.
    fn paste(window: &mut TestWindow<crate::Explorer>, serial: u32) {
        window.with(|explorer, desk| {
            desk.clipboard().serial(serial);
            let id = explorer.window;
            explorer.command(desk, id, 102);
        });
        window.settle_transfers();
    }

    fn put_on_clipboard(window: &mut TestWindow<crate::Explorer>, clip: &Clip) {
        window.put_on_clipboard(
            drag::clipboard_payloads(clip)
                .into_iter()
                .map(|(format, bytes)| (format.to_owned(), bytes))
                .collect(),
        );
    }

    fn short_drop(window: &mut TestWindow<crate::Explorer>, path: &std::path::Path) {
        let area = seeddesk_app_file_browser::layout::compute(&window.app().app)
            .list
            .area;
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        assert!(window.drag_over(x, y, &[URI_LIST]).is_some());
        assert!(matches!(
            window.drop_at(
                x,
                y,
                vec![(
                    URI_LIST.to_owned(),
                    drag::uri_list(&[path.to_owned()]).into_bytes()
                )],
                DndAction::Copy
            ),
            shell::DropTaking::Read(_)
        ));
        assert!(
            window.app().dropped_completion.is_some(),
            "the competing real drop was admitted"
        );
    }

    fn operations(work: &FileWork) -> Vec<crate::Request> {
        work.requests
            .try_iter()
            .filter_map(|request| match request {
                crate::Request::FileOperation(operation) => {
                    Some(seeddesk_app_file_browser::test_support::admitted_file_request(operation))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_prepared_drag_starts_only_for_its_still_held_pointer_generation() {
        let scratch = Directory::new("explorer-prepared-drag");
        for index in 0..256 {
            scratch.write(format!("file-{index:03}"), b"keep");
        }
        let (mut window, _work) = window(&scratch);
        window.with(|explorer, _| {
            explorer.app.key(
                seeddesk_app_file_browser::keys::Key::Character,
                seeddesk_ui::TextFieldModifiers {
                    control: true,
                    ..Default::default()
                },
                Some("a"),
            );
        });
        let row = seeddesk_app_file_browser::layout::compute(&window.app().app)
            .list
            .rows[0]
            .0;
        let x = f64::from(row.centre_x());
        let y = f64::from(row.centre_y());
        let travel = f64::from(seeddesk_app_file_browser::theme::role_drag_threshold() + 1);
        window
            .move_to(x, y)
            .press(shell::BTN_LEFT)
            .move_to(x + travel, y);
        assert_eq!(window.app().file_lists.held_for_test(), 1);
        let abandoned = window.app().preparing_drag.unwrap();
        assert!(window.app().carried.is_none());
        window.release(shell::BTN_LEFT);
        release(&mut window);
        assert!(window.app().carried.is_none());
        assert!(!window.with(|_, desk| desk.carrying()));

        window
            .move_to(x, y)
            .press(shell::BTN_LEFT)
            .move_to(x + travel, y);
        assert_ne!(window.app().preparing_drag, Some(abandoned));
        assert_eq!(window.app().file_lists.held_for_test(), 1);
        window.with(|explorer, desk| {
            let (id, reply) = explorer.file_lists.release_for_test().unwrap();
            let Reply::Complete(done) = &reply else {
                panic!("a prepared drag")
            };
            let Done::Dragged {
                prepared: Ok(prepared),
                ..
            } = done.get()
            else {
                panic!("the drag was encoded by its worker");
            };
            let (raw, carrying) = prepared.as_ref();
            assert_eq!(raw.paths().len(), 256);
            assert!(carrying.payload(URI_LIST).is_some());
            assert!(carrying.payload(drag::UTF8_TEXT).is_some());
            assert!(carrying.payload(drag::PLAIN_TEXT).is_some());
            explorer.file_list_done(desk, id, reply);
            assert!(desk.carrying());
        });
        assert_eq!(
            window.app().carried.as_ref().unwrap().get().paths().len(),
            256
        );
        assert!(window.app().preparing_drag.is_none());
        window.release(shell::BTN_LEFT);
    }

    #[test]
    fn only_the_newest_list_of_each_kind_is_answered_and_one_runs_at_a_time() {
        let (finished, _answers) = channel::channel();
        let mut lists = FileLists::new(finished);
        lists.hold_for_test();
        let long = |lines| {
            let cleanup = ContentRetirement::acquire().expect("file-list cleanup admitted");
            Retained::new(drop_job(ContentBytes::from_vec(long_list(lines))), cleanup)
        };
        assert!(lists.run(long(20_001)).is_none());
        assert!(lists.run(long(20_002)).is_none());
        assert!(lists.run(long(20_003)).is_none());
        assert_eq!(
            lists.held_for_test(),
            1,
            "one runs at a time, and only the newest waits behind it"
        );
        assert!(lists.awaits(Kind::Drop));
        assert!(!lists.awaits(Kind::Paste) && !lists.awaits(Kind::Copy));
        let (first, done) = lists.release_for_test().unwrap();
        assert!(
            lists.finished(first, done).is_none(),
            "an answer nobody wants any more is retired"
        );
        assert_eq!(lists.held_for_test(), 1, "the newest starts once it ends");
        let (third, done) = lists.release_for_test().unwrap();
        let Some(Reply::Complete(done)) = lists.finished(third, done) else {
            panic!("the newest drop's paths are answered");
        };
        let (done, cleanup) = done.into_parts();
        let Done::Dropped(Ok(Some(prepared))) = done else {
            panic!("the whole list was read")
        };
        let paths = prepared.paths();
        assert_eq!(paths.len(), 20_003);
        assert_eq!(paths[0], PathBuf::from("/gone/000000"));
        cleanup.retire(prepared);
        assert!(!lists.awaits(Kind::Drop));

        assert!(lists.run(long(20_004)).is_none());
        let cleanup = ContentRetirement::acquire().expect("file-list cleanup admitted");
        let short = lists.run(Retained::new(
            drop_job(ContentBytes::from_vec(b"file:///a\r\n".to_vec())),
            cleanup,
        ));
        let Some(Reply::Complete(done)) = short else {
            panic!("a short drop is read at once");
        };
        let (done, cleanup) = done.into_parts();
        let Done::Dropped(Ok(Some(prepared))) = done else {
            panic!("the short list was read")
        };
        let paths = prepared.paths();
        assert_eq!(paths, [PathBuf::from("/a")]);
        cleanup.retire(prepared);
        let (fourth, done) = lists.release_for_test().unwrap();
        assert!(lists.finished(fourth, done).is_none());
        assert!(lists.release_for_test().is_none());
        owned_work::finish_retirements_for_test();
    }

    #[test]
    fn a_long_cut_pastes_once_read_and_clears_only_the_copy_it_was_read_from() {
        for (newer_copy, competing) in [(false, false), (true, false), (false, true)] {
            let scratch = Directory::new("explorer-long-paste");
            let (mut window, requests) = window(&scratch);
            let clip = long_clip(&scratch, true);
            put_on_clipboard(&mut window, &clip);
            paste(&mut window, 7);
            assert_eq!(
                window.app().file_lists.held_for_test(),
                1,
                "the list is read on its own thread"
            );
            assert!(window.copied(COPIED_FILES).is_some());
            scratch.write("elsewhere/marker", b"kept");
            navigate(&mut window, &requests, &scratch.join("elsewhere"));
            if newer_copy {
                window.put_text_on_clipboard("newer");
            }
            if competing {
                short_drop(&mut window, &scratch.join("other-source"));
            }
            release(&mut window);
            let admitted = operations(&requests);
            if competing {
                assert!(
                    matches!(admitted.as_slice(), [crate::Request::CopyMany { from, into }] if from == &[scratch.join("other-source")] && into == &scratch.join("elsewhere")),
                    "the delayed paste starts no work behind the competing drop: {admitted:?}"
                );
            } else {
                assert!(
                    matches!(admitted.as_slice(), [crate::Request::MoveMany { from, into }]
                    if from == &clip.paths && into == &scratch.path),
                    "the delayed paste keeps the destination captured by Ctrl+V: {admitted:?}"
                );
            }
            if newer_copy {
                assert_eq!(
                    window.copied_text().as_deref(),
                    Some("newer"),
                    "a newer copy is left where it is"
                );
            } else if competing {
                assert!(
                    window.copied(COPIED_FILES).is_some(),
                    "a refused paste does not spend the cut receipt"
                );
            } else {
                assert!(
                    window.copied(COPIED_FILES).is_none(),
                    "a cut whose move began is spent"
                );
            }
        }
        owned_work::finish_retirements_for_test();
    }

    #[test]
    fn a_long_copy_is_offered_once_written_and_a_paste_meanwhile_waits_for_it() {
        let scratch = Directory::new("explorer-long-copy");
        let (mut window, _requests) = window(&scratch);
        let clip = long_clip(&scratch, true);
        window.with(|explorer, desk| {
            desk.clipboard().serial(3);
            let cleanup =
                ContentRetirement::acquire().expect("copy cleanup admitted before export");
            explorer.queue_clipboard(WindowClipboard::Files(clip.clone()), Some(cleanup));
            explorer.settle_clipboard(desk);
        });
        paste(&mut window, 4);
        assert!(
            window.copied(COPIED_FILES).is_none(),
            "nothing is offered before it is written"
        );
        assert_eq!(window.app().file_lists.held_for_test(), 1);
        release(&mut window);
        assert_eq!(
            window.copied(COPIED_FILES),
            drag::clipboard_payload(&clip, COPIED_FILES)
        );
        assert_eq!(
            window.copied(URI_LIST),
            drag::clipboard_payload(&clip, URI_LIST)
        );
        // The paste asked for meanwhile reads this copy, never the one
        // before it, and moves what it names.
        window.settle_transfers();
        assert_eq!(window.app().file_lists.held_for_test(), 1);
        release(&mut window);
        assert!(window.copied(COPIED_FILES).is_none());

        window.with(|explorer, desk| {
            desk.clipboard().serial(5);
            let cleanup =
                ContentRetirement::acquire().expect("copy cleanup admitted before export");
            explorer.queue_clipboard(WindowClipboard::Files(clip.clone()), Some(cleanup));
            explorer.queue_clipboard(WindowClipboard::Offer("newer".to_owned()), None);
            explorer.settle_clipboard(desk);
        });
        release(&mut window);
        assert_eq!(window.copied_text().as_deref(), Some("newer"));
        assert!(window.copied(COPIED_FILES).is_none());
        owned_work::finish_retirements_for_test();
    }

    #[test]
    fn only_a_move_is_asked_for_over_the_trash() {
        let scratch = Directory::new("explorer-trash-drop-wish");
        let (mut window, _work) = window(&scratch);
        let (trash, list) = {
            let app = &window.app().app;
            let layout = seeddesk_app_file_browser::layout::compute(app);
            let index = app
                .places
                .iter()
                .position(|place| {
                    place.path == std::path::Path::new(seeddesk_app_file_browser::trash::VIEW)
                })
                .expect("File Explorer offers the Trash among its places");
            (layout.sidebar.places[index], layout.list.area)
        };
        let wish = window
            .drag_over(
                f64::from(trash.x + trash.width / 2),
                f64::from(trash.centre_y()),
                &[URI_LIST],
            )
            .expect("the Trash takes files");
        assert_eq!(wish.actions, DndAction::Move);
        let wish = window
            .drag_over(
                f64::from(list.centre_x()),
                f64::from(list.centre_y()),
                &[URI_LIST],
            )
            .expect("the open folder takes files");
        assert_eq!(wish.actions, DndAction::Move | DndAction::Copy);
    }

    #[test]
    fn a_long_dropped_list_is_adopted_once_read_and_closing_meanwhile_refuses_it() {
        for (close, competing) in [(false, false), (true, false), (false, true)] {
            let scratch = Directory::new("explorer-long-drop");
            let (mut window, requests) = window(&scratch);
            let list = drag::uri_list(&long_clip(&scratch, false).paths);
            let area = seeddesk_app_file_browser::layout::compute(&window.app().app)
                .list
                .area;
            let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
            assert!(window.drag_over(x, y, &[URI_LIST]).is_some());
            let taking = window.drop_at(
                x,
                y,
                vec![(URI_LIST.to_owned(), list.into_bytes())],
                DndAction::Copy,
            );
            assert!(matches!(taking, shell::DropTaking::Read(want) if want.is_content()));
            assert_eq!(window.app().file_lists.held_for_test(), 1);
            assert_eq!(
                window.drop_adopted(),
                None,
                "the source waits until the list is read"
            );
            scratch.write("elsewhere/marker", b"kept");
            navigate(&mut window, &requests, &scratch.join("elsewhere"));
            window.with(|explorer, _| {
                explorer
                    .app
                    .drag_action(seeddesk_app_file_browser::app::DropAction::Move);
            });
            if close {
                window.with(|explorer, _| explorer.refuse_drop());
                assert_eq!(window.drop_adopted(), Some(false));
            }
            if competing {
                put_on_clipboard(
                    &mut window,
                    &Clip {
                        paths: vec![scratch.join("other-source")],
                        cut: false,
                    },
                );
                paste(&mut window, 11);
            }
            release(&mut window);
            assert_eq!(
                window.app().dropped_completion.is_some(),
                !close && !competing,
                "a drop is adopted once its list is read, unless it was refused"
            );
            let admitted = operations(&requests);
            if close {
                assert!(admitted.is_empty(), "a closed drop starts no file work");
            } else if competing {
                assert!(
                    matches!(admitted.as_slice(), [crate::Request::Copy { from, into }] if from == &scratch.join("other-source") && into == &scratch.join("elsewhere")),
                    "the delayed drop starts no work behind a competing paste: {admitted:?}"
                );
                assert_eq!(
                    window.drop_adopted(),
                    Some(false),
                    "refusal is not success to the source"
                );
            } else {
                assert!(
                    matches!(admitted.as_slice(), [crate::Request::CopyMany { from, into }]
                        if from.len() == 6000 && into == &scratch.path),
                    "the delayed drop keeps its original destination and Copy action: {admitted:?}"
                );
            }
        }
        owned_work::finish_retirements_for_test();
    }
}
