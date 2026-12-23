//! End-to-end file recovery tests using real worker threads, mount-namespace tmpfs volumes (real
//! mount table and device numbers), inode checks, and rendered pixels. Replaces VM case
//! file-recovery (German keymap Ctrl+Y stays in apps/file-explorer/src/keymap_tests.rs).

use super::{
    App, Clip, ContextMenuAction, DialogKind, DialogStop, DropAction, Focus, Key, ListOwner,
    Request, WindowClipboard,
};
use crate::conflict::Choice;
use crate::layout;
use crate::test_helpers::{
    alt, carries_colour, connection, control, network_reply as make_network_reply, outcome,
    pixel_at, plain, render_pixels, shift,
};
use crate::test_support::{isolated_test, isolated_test_on_a_volume};
use crate::text::Text;
use crate::theme;
use crate::worker::{self, Event};
use seeddesk_ui::TextFieldModifiers;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

/// Which filesystem object one name is, so that a move is told apart from a
/// copy that left something with the same bytes behind.
#[track_caller]
fn identity(path: &Path) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path)
        .unwrap_or_else(|error| panic!("{} is not there: {error}", path.display()));
    (metadata.dev(), metadata.ino())
}

fn gone(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn network_reply(
    conn: crate::network_locations_protocol::Connection,
) -> crate::network_locations_protocol::Reply {
    make_network_reply(vec![conn])
}

fn network_location(path: &Path) -> crate::network_locations_protocol::Connection {
    let mut conn = connection(
        "a".repeat(32),
        "Owned service reply",
        crate::network_locations_protocol::State::Disconnected,
    );
    conn.local_path = path.to_owned();
    conn
}

/// A Connect completion belongs to the command this window dispatched;
/// ordinary service observations cannot grant its navigation authority.
#[track_caller]
fn take_network_connect(window: &mut Window, expected_id: &str) -> crate::network::SubmissionId {
    let requests = window.app.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "one press dispatches one owned connection"
    );
    match requests.into_iter().next().unwrap() {
        Request::NetworkOwned(command) => {
            assert!(matches!(&command.request,
                crate::network_locations_protocol::Request::Connect { id } if id == expected_id));
            command.identity
        }
        request => panic!("connection was not owned: {request:?}"),
    }
}

/// Consume the real worker's typed answer without materializing a legacy
/// projection, leaving delivery held so a stale answer can be presented first.
struct HeldListing {
    request: u64,
    path: PathBuf,
    failed: bool,
    event: Event,
}

fn held_network_listing(window: &mut Window) -> HeldListing {
    let requests: Vec<_> = window
        .app
        .take_requests()
        .into_iter()
        .filter(|request| {
            !matches!(
                request,
                Request::Space { .. } | Request::SpaceMeasured { .. } | Request::CancelMainListing
            )
        })
        .collect();
    assert_eq!(requests.len(), 1, "one navigation owns one listing");
    let request = requests.into_iter().next().unwrap();
    let (identity, path) = match &request {
        Request::ListDirectory { request, path, .. } => (*request, path.clone()),
        other => panic!("navigation did not ask for a listing: {other:?}"),
    };
    window.requests.as_ref().unwrap().send(request).unwrap();
    loop {
        let event = window
            .events
            .recv_timeout(WORKER_HANG_GUARD)
            .expect("the listing worker answered");
        let failed = match &event {
            Event::DirectoryListed {
                request,
                path: answered,
                entries,
            } => {
                assert_eq!(*request, identity);
                assert_eq!(*answered, path);
                entries.is_err()
            }
            Event::ListingReady(replies) => {
                let response = replies.take().expect("the held listing payload");
                assert_eq!(response.identity, identity);
                let failed = response.result.is_err();
                replies.replace(response);
                failed
            }
            Event::ListingCapacity { .. } => {
                window.app.worker_event(event);
                continue;
            }
            other => panic!("listing answered with {other:?}"),
        };
        return HeldListing {
            request: identity,
            path,
            failed,
            event,
        };
    }
}

#[test]
fn network_connected_waits_for_each_windows_exact_worker_listing() {
    use crate::network_locations_protocol::State;
    use seeddesk_app_ui::inventory::ContentState;
    let Some(environment) = isolated_test("network-listing") else {
        return;
    };
    let directory = environment.home.join("contents");
    fs::create_dir(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("actual-worker-result"), b"owned bytes").unwrap();
    let path = environment.home.join("mounted-alias");
    std::os::unix::fs::symlink(&directory, &path).unwrap();
    let mut first = Window::open(&environment.home, &environment.home, &environment.home);
    let mut second = Window::open(&environment.home, &environment.home, &environment.home);
    let mut connection = network_location(&path);
    for window in [&mut first, &mut second] {
        window
            .app
            .network_received(Ok(network_reply(connection.clone())));
        window.app.network.assume_settled();
        window
            .app
            .activate(layout::Target::NetworkLocation(0), false);
        let connect = take_network_connect(window, &connection.location.id);
        let mut unrelated = connection.clone();
        unrelated.location.id = "b".repeat(32);
        unrelated.state = State::Connected;
        window.app.network_received(Ok(network_reply(unrelated)));
        assert_eq!(window.app.directory, environment.home);
        assert!(window.app.take_requests().is_empty());
        window
            .app
            .network_owned_received(connect, Ok(network_reply(connection.clone())));
        assert_eq!(window.app.directory, environment.home);
        assert!(window.app.take_requests().is_empty());
    }
    connection.state = State::Connected;
    connection.mount_identity = Some(17);
    first
        .app
        .network_received(Ok(network_reply(connection.clone())));
    second
        .app
        .network_received(Ok(network_reply(connection.clone())));
    let first_answer = held_network_listing(&mut first);
    let second_answer = held_network_listing(&mut second);
    assert_ne!(first_answer.request, second_answer.request);
    for window in [&first, &second] {
        assert!(!window.app.network.panel_open());
        assert_eq!(window.app.directory, path);
        assert_eq!(window.app.location_state(), ContentState::Pending);
        assert_eq!(window.app.row_count(), 0);
    }
    // Another window's real, successful result cannot satisfy this request.
    second.app.directory_listed(
        first_answer.request,
        first_answer.path.clone(),
        Ok(Vec::new()),
    );
    assert_eq!(second.app.location_state(), ContentState::Pending);
    assert!(!first_answer.failed && !second_answer.failed);
    first.app.worker_event(first_answer.event);
    second.app.worker_event(second_answer.event);
    first.settle();
    second.settle();
    for window in [&mut first, &mut second] {
        assert_eq!(window.app.location_state(), ContentState::Ready);
        assert_eq!(window.app.row(0).unwrap().name, "actual-worker-result");
        assert_eq!(
            fs::read(window.app.row(0).unwrap().path.clone()).unwrap(),
            b"owned bytes"
        );
        window
            .app
            .network_received(Ok(network_reply(connection.clone())));
        assert!(
            window.app.take_requests().is_empty(),
            "a repeated service poll restarted navigation"
        );
    }
}

#[test]
fn network_cancelled_question_cannot_navigate_or_paste_into_its_replacement() {
    use crate::network_locations_protocol::{Question, Request as NetworkRequest, State};
    let Some(environment) = isolated_test("network-question") else {
        return;
    };
    let mut window = Window::open(&environment.home, &environment.home, &environment.home);
    let mut connection = network_location(&environment.home.join("remote"));
    window
        .app
        .network_received(Ok(network_reply(connection.clone())));
    window.app.network.assume_settled();
    window
        .app
        .activate(layout::Target::NetworkLocation(0), false);
    let connect = take_network_connect(&mut window, &connection.location.id);
    connection.state = State::NeedsAuthentication;
    connection.question = Some(Question {
        serial: 41,
        text: "Passphrase".into(),
        confirmation: false,
    });
    window
        .app
        .network_owned_received(connect, Ok(network_reply(connection.clone())));
    window.app.network.assume_settled();
    let panel = window.app.network.panel_identity();
    let (_, paste) = window.app.window_key(Key::Character, control(), Some("v"));
    assert!(matches!(paste, Some(WindowClipboard::Wanted)));
    window.app.activate(layout::Target::Network(20), false);
    assert!(matches!(window.app.take_requests().as_slice(),
        [Request::Network(NetworkRequest::Answer { id, serial: 41, answer: None })]
            if *id == connection.location.id));
    connection.question = None;
    connection.state = State::Disconnected;
    window
        .app
        .network_received(Ok(network_reply(connection.clone())));
    assert_eq!(window.app.directory, environment.home);
    assert_eq!(window.app.network.panel_identity(), panel);
    assert!(window.app.network.open_when_connected.is_none());
    window.app.activate(layout::Target::Network(2), false);
    let connect = take_network_connect(&mut window, &connection.location.id);
    connection.state = State::NeedsAuthentication;
    connection.question = Some(Question {
        serial: 42,
        text: "Passphrase".into(),
        confirmation: false,
    });
    window
        .app
        .network_owned_received(connect, Ok(network_reply(connection)));
    window.app.network.assume_settled();
    assert!(!window.app.paste_from_window("answer to the old question"));
    assert!(window.app.network.answer.is_empty());
    window
        .app
        .window_key(Key::Character, plain(), Some("new answer"));
    window.app.window_key(Key::Enter, plain(), None);
    assert!(matches!(window.app.take_requests().as_slice(),
        [Request::Network(NetworkRequest::Answer { serial: 42, answer: Some(answer), .. })]
            if answer == "new answer"));
    window.app.window_key(Key::Enter, plain(), None);
    assert!(
        window.app.take_requests().is_empty(),
        "one question was answered twice"
    );
    assert_eq!(window.app.directory, environment.home);
}

#[test]
fn network_service_error_and_failed_worker_listing_never_report_ready_content() {
    use crate::network_locations_protocol::State;
    use seeddesk_app_ui::inventory::ContentState;
    let Some(environment) = isolated_test("network-listing-failure") else {
        return;
    };
    let path = environment.home.join("missing-alias");
    let target = environment.home.join("vanishing");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let mut window = Window::open(&environment.home, &environment.home, &environment.home);
    let mut connection = network_location(&path);
    window
        .app
        .network_received(Ok(network_reply(connection.clone())));
    window.app.network.assume_settled();
    window
        .app
        .activate(layout::Target::NetworkLocation(0), false);
    let connect = take_network_connect(&mut window, &connection.location.id);
    window
        .app
        .network_owned_received(connect, Ok(network_reply(connection.clone())));
    window
        .app
        .network_received(Err("The service could not answer.".into()));
    assert!(window.app.network.panel_open());
    assert_eq!(window.app.network.error, "The service could not answer.");
    assert_eq!(window.app.directory, environment.home);
    assert!(window.app.take_requests().is_empty());
    connection.state = State::Connected;
    connection.mount_identity = Some(23);
    window.app.network_received(Ok(network_reply(connection)));
    assert_eq!(
        window.app.directory, path,
        "the real navigation check succeeded"
    );
    // It disappears after navigation checked it, before the held listing.
    fs::remove_dir(&target).unwrap();
    let held = held_network_listing(&mut window);
    assert!(
        held.failed,
        "the real worker must inspect the absent target"
    );
    assert_eq!(window.app.location_state(), ContentState::Pending);
    window.app.worker_event(held.event);
    assert_eq!(window.app.location_state(), ContentState::Failed);
    assert_eq!(window.app.row_count(), 0);
    assert!(!window.app.notice.text().is_empty());
}

/// 120s hang-detection guard (not a timing SLA): file ops take milliseconds, so this only trips on
/// an actual worker hang even on starved/oversubscribed hosts.
const WORKER_HANG_GUARD: Duration = Duration::from_secs(120);

struct Window {
    app: App,
    requests: Option<mpsc::Sender<Request>>,
    events: mpsc::Receiver<Event>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Told once the worker thread's loop has returned.
    ended: mpsc::Receiver<()>,
    clipboard: Option<Clip>,
    /// Where this test's Trash lives: the private home and every volume the
    /// test mounted below it. See [`crate::trash::list_under`].
    trash_under: PathBuf,
    /// True when using File Explorer's own routed workers (Window::open_routed), where device and
    /// place services emit independent answers forwarded by the event loop.
    routed: bool,
    /// What the person will say to each question about a taken name, in order.
    answers: std::collections::VecDeque<Reply>,
}

/// One answer, given from the keys: nobody in these tests aims at a button.
#[derive(Clone, Copy, Debug)]
enum Reply {
    One(Choice),
    All(Choice),
    Escape,
}

impl Window {
    #[track_caller]
    fn open(home: &Path, start: &Path, trash_under: &Path) -> Self {
        Self::open_with(home, start, trash_under, false)
    }

    /// The same window on the workers File Explorer itself starts
    /// ([`worker::spawn`]), where the open folder is read on a lane of its own
    /// and answered as the listing model.
    #[track_caller]
    fn open_routed(home: &Path, start: &Path, trash_under: &Path) -> Self {
        Self::open_with(home, start, trash_under, true)
    }

    #[track_caller]
    fn open_with(home: &Path, start: &Path, trash_under: &Path, routed: bool) -> Self {
        let (sender, events) = mpsc::channel::<Event>();
        let sender = Mutex::new(sender);
        let (requests, worker, ended) = if routed {
            let requests = worker::spawn(move |event| {
                sender.lock().expect("the event sender").send(event).is_ok()
            });
            let (_finished, ended) = mpsc::channel::<()>();
            (requests, None, ended)
        } else {
            let (requests, received) = mpsc::channel::<Request>();
            let (finished, ended) = mpsc::channel::<()>();
            let worker = std::thread::spawn(move || {
                worker::run(&received, &move |event| {
                    sender.lock().expect("the event sender").send(event).is_ok()
                });
                let _ = finished.send(());
            });
            (requests, Some(worker), ended)
        };
        let mut window = Self {
            app: App::fixture(
                Text::new().expect("the font"),
                home.to_owned(),
                start.to_owned(),
            ),
            requests: Some(requests),
            events,
            worker,
            ended,
            clipboard: None,
            trash_under: trash_under.to_owned(),
            routed,
            answers: std::collections::VecDeque::new(),
        };
        window.settle();
        window
    }

    #[track_caller]
    fn send_request(&self, request: Request, what: &str) {
        self.requests
            .as_ref()
            .expect("the worker is running")
            .send(request)
            .unwrap_or_else(|error| panic!("the worker takes {what}: {error}"));
    }

    /// The next event the worker sends that `wanted` is waiting for. On File
    /// Explorer's own workers, whatever else arrives first is handed to the
    /// window; on the single test worker, anything else fails the test.
    #[track_caller]
    fn next_event(&mut self, waiting: &str, wanted: impl Fn(&Event) -> bool) -> Event {
        loop {
            match self.events.recv_timeout(WORKER_HANG_GUARD) {
                Ok(event) if wanted(&event) => return event,
                Ok(event) if self.routed => {
                    self.app.worker_event(event);
                }
                Ok(event) => panic!("{waiting} answered with {event:?}"),
                Err(error) => panic!("{waiting} was not answered: {error}"),
            }
        }
    }

    /// Pumps browser requests and worker events until idle; ignores disk-space queries and scopes
    /// Trash listing under trash_under instead of machine Trash, failing on unexpected requests.
    #[track_caller]
    fn settle(&mut self) {
        loop {
            let requests = self.app.take_requests();
            if requests.is_empty() {
                return;
            }
            for request in requests {
                match request {
                    Request::Space { .. }
                    | Request::SpaceMeasured { .. }
                    | Request::CancelMainListing => {}
                    request @ Request::InspectNavigation { .. } => {
                        // File Explorer's router answers a check on its own
                        // executor; the single file worker answers none.
                        let event = if self.routed {
                            self.send_request(request, "navigation check");
                            self.next_event("navigation", |event| {
                                matches!(event, Event::NavigationInspected { .. })
                            })
                        } else {
                            worker::check_answer(request).expect("a navigation check")
                        };
                        self.app.worker_event(event);
                    }
                    request @ Request::PreparePermanentDelete(_) => {
                        self.send_request(request, "deletion preparation");
                        let event = self.next_event("deletion preparation", |event| {
                            matches!(event, Event::PermanentDeletePrepared { .. })
                        });
                        self.app.worker_event(event);
                    }
                    request @ Request::Listing(_)
                        if match &request {
                            Request::Listing(slot) => slot.pending_identity().is_none(),
                            _ => false,
                        } =>
                    {
                        // Cleared slots still owe their notification to the
                        // worker, but an empty notification has no reply.
                        self.send_request(request, "empty listing notification");
                    }
                    request @ (Request::ListDirectory { .. } | Request::Listing(_)) => {
                        self.send_request(request, "the listing");
                        loop {
                            let event = self.next_event("the listing", |event| {
                                matches!(
                                    event,
                                    Event::DirectoryListed { .. }
                                        | Event::ListingReady(_)
                                        | Event::ListingCapacity { .. }
                                )
                            });
                            let answered = !matches!(event, Event::ListingCapacity { .. });
                            self.app.worker_event(event);
                            if answered {
                                break;
                            }
                        }
                        if let Some((_, clip, _cleanup)) = self.app.take_listing_file_copy() {
                            self.clipboard = Some(clip);
                        }
                    }
                    Request::TrashList { request } => {
                        let listing = crate::trash::list_under(&self.trash_under);
                        assert!(listing.failures.is_empty(), "{:?}", listing.failures);
                        self.app.trash_listed(request, listing);
                    }
                    Request::FileOperation(operation) => {
                        let asked = format!("{operation:?}");
                        self.send_request(Request::FileOperation(operation), "the request");
                        while self.app.file_operation_pending() {
                            // The device service answers whenever it likes on
                            // File Explorer's own workers.
                            let Event::FileOperation { identity, event } = self
                                .next_event(&asked, |event| {
                                    matches!(event, Event::FileOperation { .. })
                                })
                            else {
                                unreachable!("only file work was waited for");
                            };
                            assert!(self.app.file_operation_event(identity, *event));
                            self.answer_question();
                        }
                    }
                    request => panic!("the recovery flow never asks for {request:?}"),
                }
            }
        }
    }

    /// Answer an open question about a taken name, walking to the answer with the arrows.
    #[track_caller]
    fn answer_question(&mut self) {
        if !self
            .app
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.conflict().is_some())
        {
            return;
        }
        let reply = self
            .answers
            .pop_front()
            .expect("a question nobody has an answer for");
        let wanted = match reply {
            Reply::Escape => {
                self.app.window_key(Key::Escape, plain(), None);
                return;
            }
            Reply::All(choice) => {
                self.app.window_key(Key::Tab, shift(), None);
                self.app.window_key(Key::Tab, shift(), None);
                let dialog = self.app.dialog.as_ref().unwrap();
                assert_eq!(dialog.key_stop(), Some(DialogStop::Checkbox));
                self.app.window_key(Key::Character, plain(), Some(" "));
                assert!(self.app.dialog.as_ref().unwrap().apply_all);
                choice
            }
            Reply::One(choice) => choice,
        };
        for _ in 0..5 {
            let standing = self.app.dialog.as_ref().unwrap().key_stop();
            if standing == Some(DialogStop::Choice(wanted)) {
                break;
            }
            self.app.window_key(Key::Right, plain(), None);
        }
        assert_eq!(
            self.app.dialog.as_ref().unwrap().key_stop(),
            Some(DialogStop::Choice(wanted)),
            "the arrows reach every answer"
        );
        self.app.window_key(Key::Enter, plain(), None);
    }

    fn key(&mut self, key: Key, modifiers: TextFieldModifiers, text: Option<&str>) {
        let (_, clipboard) = self.app.window_key(key, modifiers, text);
        match clipboard {
            None => {}
            Some(WindowClipboard::Files(clip)) => self.clipboard = Some(clip),
            Some(WindowClipboard::WantedFiles) => {
                let clip = self.clipboard.clone().expect("files on the clipboard");
                // A cut that began is spent, and File Explorer takes it off
                // its clipboard, as pasting a cut inside one window does.
                if self.app.paste_files_from_window(clip.clone()) && clip.cut {
                    self.clipboard = None;
                }
            }
            Some(other) => panic!("the recovery flow never asks the clipboard for {other:?}"),
        }
        self.settle();
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.key(Key::Character, plain(), Some(&character.to_string()));
        }
    }

    fn press(&mut self, rectangle: impl Fn(&layout::Layout) -> crate::geom::Rect) {
        let layout = layout::compute(&self.app);
        let area = rectangle(&layout);
        let target = layout
            .target_at(
                f64::from(area.x + area.width / 2),
                f64::from(area.centre_y()),
            )
            .expect("something is drawn there");
        self.app.activate(target, false);
        self.settle();
    }

    fn go(&mut self, address: &str) {
        if self.app.focus != Focus::List {
            self.key(Key::Escape, plain(), None);
        }
        assert_eq!(self.app.focus, Focus::List);
        self.key(Key::Character, control(), Some("l"));
        assert_eq!(self.app.focus, Focus::Path);
        // Ctrl+L selects the whole path, so the address replaces it.
        self.type_text(address);
        self.key(Key::Enter, plain(), None);
        assert_eq!(self.app.focus, Focus::List);
        assert_eq!(self.app.directory, Path::new(address));
    }

    fn open_trash_at(&mut self, name: &str) {
        self.key(Key::Character, control(), Some("l"));
        self.type_text(crate::trash::VIEW);
        self.key(Key::Enter, plain(), None);
        assert!(self.app.in_trash());
        self.press(|layout| layout.toolbar.filter);
        assert_eq!(self.app.focus, Focus::Filter);
        self.type_text(name);
        self.key(Key::Enter, plain(), None);
        assert_eq!(self.app.filter.text(), name, "the filter keeps its words");
        assert_eq!(
            self.app.focus,
            Focus::List,
            "Enter hands the keys to the list"
        );
        assert!(self.app.in_trash());
        let index = self.row_named(name);
        self.press(|layout| {
            layout
                .list
                .rows
                .iter()
                .find(|(_, drawn)| *drawn == index)
                .expect("the item's row is drawn")
                .0
        });
        assert_eq!(self.app.selection_count(), 1);
        assert_eq!(self.app.selected, Some(index));
        assert_trash_drawn_with(&self.app, name);
    }

    fn row_named(&self, name: &str) -> usize {
        (0..self.app.row_count())
            .find(|index| self.app.row(*index).is_some_and(|entry| entry.name == name))
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    /// End walks to the last row, which is where the one file of a directory
    /// of folders stands.
    fn last_row(&mut self, name: &str) {
        self.key(Key::End, plain(), None);
        let index = self.row_named(name);
        assert_eq!(self.app.selected, Some(index), "End chose {name}");
        assert_eq!(self.app.selection_count(), 1);
    }

    fn dialog_title(&self) -> &str {
        &self.app.dialog.as_ref().expect("a question stands").title
    }

    fn move_to_trash(&mut self, name: &str) {
        self.last_row(name);
        self.key(Key::Delete, plain(), None);
        assert_eq!(self.dialog_title(), format!("Move {name} to Trash?"));
        self.key(Key::Enter, plain(), None);
        assert!(self.app.dialog.is_none(), "{:?}", self.app.notice.text());
    }

    fn drop_on(
        &mut self,
        rectangle: impl Fn(&App, &layout::Layout) -> crate::geom::Rect,
        action: DropAction,
        paths: Vec<PathBuf>,
    ) -> Option<u64> {
        let layout = layout::compute(&self.app);
        let area = rectangle(&self.app, &layout);
        self.app.drag_moved(
            f64::from(area.x + area.width / 2),
            f64::from(area.centre_y()),
        );
        self.app.drag_action(action);
        if !self.app.drop_began() {
            return None;
        }
        let prepared = self
            .app
            .drop_preparation()
            .expect("the landing was kept")
            .prepare(paths)
            .expect("the paths fit");
        let owner = self.app.adopt_prepared_drop(prepared).ok()?;
        self.settle();
        Some(owner)
    }

    fn action(&mut self, action: ContextMenuAction) {
        self.key(Key::Character, alt(), Some("a"));
        let rows = self.app.menu_rows();
        assert_eq!(
            rows,
            [
                ContextMenuAction::Restore,
                ContextMenuAction::RestoreTo,
                ContextMenuAction::PermanentDelete,
                ContextMenuAction::EmptyTrash,
                ContextMenuAction::Undo,
                ContextMenuAction::DirectoriesFirst,
            ]
        );
        let at = rows
            .iter()
            .position(|row| *row == action)
            .expect("Actions offers it in the Trash");
        for _ in 0..=at {
            self.key(Key::Down, plain(), None);
        }
        assert_eq!(self.app.menu_choice(), Some(action));
        self.key(Key::Enter, plain(), None);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        drop(self.requests.take());
        let Some(worker) = self.worker.take() else {
            return;
        };
        // A test already failing may have failed on a worker that hangs;
        // waiting for it here would hang the job the guard just saved.
        if std::thread::panicking() {
            return;
        }
        match self.ended.recv_timeout(WORKER_HANG_GUARD) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                worker.join().expect("the worker thread ended cleanly");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                "the worker thread did not end within {WORKER_HANG_GUARD:?} of its window \
                 closing: it hangs"
            ),
        }
    }
}

fn trash_place(app: &App, layout: &layout::Layout) -> crate::geom::Rect {
    let index = app
        .places
        .iter()
        .position(|place| place.path == Path::new(crate::trash::VIEW))
        .expect("File Explorer offers the Trash among its places");
    layout.sidebar.places[index]
}

#[track_caller]
fn assert_trash_drawn_with(app: &App, name: &str) {
    let pixels = render_pixels(app, false);
    let layout = layout::compute(app);
    let place = trash_place(app, &layout);
    assert_eq!(
        pixel_at(&pixels, app, place.x + 8, place.centre_y()),
        theme::row_selected(),
        "the Trash's place is drawn as where the window is"
    );
    for (index, other) in layout.sidebar.places.iter().enumerate() {
        if *other != place {
            assert_ne!(
                pixel_at(&pixels, app, other.x + 8, other.centre_y()),
                theme::row_selected(),
                "place {index} is drawn as where the window is too"
            );
        }
    }
    let selected = app.selected.expect("an item is chosen");
    assert_eq!(app.row(selected).expect("the chosen row").name, name);
    let (row, _) = layout
        .list
        .rows
        .iter()
        .find(|(_, index)| *index == selected)
        .expect("the chosen item is drawn");
    assert_eq!(
        pixel_at(&pixels, app, row.right() - 2, row.centre_y()),
        theme::row_selected(),
        "the chosen item is drawn as chosen"
    );
    assert!(
        row.bottom() <= place.y || row.x > place.right(),
        "the item stands in the list beside the sidebar"
    );
}

#[test]
fn sshfs_move_input_routes_report_one_refusal_without_replaying_or_changing_sources() {
    use super::DropAction;
    use crate::network_locations_protocol::State;
    use crate::worker::Event;
    let Some(environment) = isolated_test("sshfs-move-input") else {
        return;
    };
    let remote = environment.home.join("owned-sshfs-path");
    let into = remote.join("rename-target");
    fs::create_dir_all(&into).unwrap();
    let source = remote.join("copied.txt");
    seeddesk_atomic_file::write(&source, b"kept original").unwrap();
    let local_source = environment.home.join("drag-source.txt");
    seeddesk_atomic_file::write(&local_source, b"kept original").unwrap();
    for drag in [false, true] {
        let source = if drag { &local_source } else { &source };
        let destination = if drag { &remote } else { &into };
        let original = identity(source);
        let mut window = Window::open(&environment.home, &remote, &environment.home);
        let mut connection = network_location(&remote);
        connection.state = State::Connected;
        window.app.network_received(Ok(network_reply(connection)));
        window.app.network.assume_settled();
        let drop_owner = if drag {
            let layout = layout::compute(&window.app);
            let area = layout.sidebar.network[0].area;
            let x = f64::from(area.x + 4);
            let y = f64::from(area.centre_y());
            assert_eq!(
                layout.target_at(x, y),
                Some(layout::Target::NetworkLocation(0))
            );
            assert!(window.app.drag_moved(x, y));
            window.app.drag_action(DropAction::Move);
            assert_eq!(&window.app.drop_target().unwrap().into, destination);
            assert!(window.app.drop_began());
            Some(window.app.adopt_drop(vec![source.clone()]).unwrap())
        } else {
            window.last_row("copied.txt");
            window.key(Key::Character, control(), Some("x"));
            window.go(into.to_str().unwrap());
            let clip = window.clipboard.clone().unwrap();
            let (_, asked) = window.app.window_key(Key::Character, control(), Some("v"));
            assert_eq!(asked, Some(WindowClipboard::WantedFiles));
            assert!(window.app.paste_files_from_window(clip));
            None
        };
        let requests = window.app.take_requests();
        let mut operations = requests.into_iter().filter_map(|request| match request {
            Request::FileOperation(operation) => Some(operation.into_parts()),
            _ => None,
        });
        let (id, request) = operations.next().expect("the input dispatches one move");
        assert!(operations.next().is_none());
        match request {
            Request::Move { from, into: target } => {
                assert_eq!(&from, source);
                assert_eq!(&target, destination);
            }
            Request::MoveMany { from, into: target } => {
                assert_eq!(from, vec![source.clone()]);
                assert_eq!(&target, destination);
            }
            request => panic!("SSHFS input dispatched another operation: {request:?}"),
        }
        // Native unsupported-rename admission stays in the VM. Deliver its
        // controlled worker failure here to exercise both actual App routes,
        // complete reporting and the terminal drag receipt without a mount.
        let reason = if drag {
            "These locations are on different filesystems. Copy the item first, then decide separately how to remove the original."
        } else {
            "This filesystem cannot safely move or rename without replacing another name. Nothing was changed. Copy the item instead, then decide separately how to remove the original."
        };
        assert!(window
            .app
            .file_operation_event(id, Event::Done(outcome(reason, true))));
        assert!(window.app.notice.text().contains("Copy the item"));
        assert!(
            window.app.dialog.is_some(),
            "the complete attention report remains available"
        );
        if let Some(owner) = drop_owner {
            assert_eq!(window.app.take_drop_receipt(), Some((owner, false)));
        }
        assert!(
            window
                .app
                .take_requests()
                .into_iter()
                .all(|request| !matches!(request, Request::FileOperation(_))),
            "a failed move is terminal; neither input route may retry it"
        );
        assert_eq!(identity(source), original);
        assert_eq!(fs::read(source).unwrap(), b"kept original");
        assert!(gone(&destination.join(source.file_name().unwrap())));
    }
}

#[test]
fn copy_through_the_window_preserves_raw_names_symlinks_and_existing_bytes() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let Some(environment) = isolated_test("window-copy-matrix") else {
        return;
    };
    let source = environment.home.join("source");
    let destination = environment.home.join("destination");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&destination).unwrap();
    let raw = OsString::from_vec(b"raw-\xff".to_vec());
    seeddesk_atomic_file::write(source.join("copied.txt"), b"from-ui").unwrap();
    seeddesk_atomic_file::write(source.join(&raw), b"raw").unwrap();
    std::os::unix::fs::symlink("copied.txt", source.join("link")).unwrap();
    let before = identity(&source.join("copied.txt"));
    let mut window = Window::open(&environment.home, &source, &environment.home);
    window.key(Key::Character, control(), Some("a"));
    assert_eq!(window.app.selection_count(), 3);
    window.key(Key::Character, control(), Some("c"));
    window.go(destination.to_str().unwrap());
    window.key(Key::Character, control(), Some("v"));
    window.answers = [Reply::All(Choice::KeepBoth)].into();
    window.key(Key::Character, control(), Some("v"));
    assert!(window.answers.is_empty(), "one answer was for all of them");
    assert_eq!(
        fs::read(destination.join("copied.txt")).unwrap(),
        b"from-ui"
    );
    assert_eq!(
        fs::read(destination.join("copied (copy).txt")).unwrap(),
        b"from-ui"
    );
    assert_eq!(fs::read(destination.join(&raw)).unwrap(), b"raw");
    assert_eq!(
        fs::read_link(destination.join("link")).unwrap(),
        Path::new("copied.txt")
    );
    assert_eq!(
        fs::read_link(destination.join("link (copy)")).unwrap(),
        Path::new("copied.txt")
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 6);
    assert_eq!(identity(&source.join("copied.txt")), before);
    assert_eq!(fs::read_dir(&source).unwrap().count(), 3);
}

#[test]
fn a_file_is_renamed_moved_trashed_and_each_step_taken_back() {
    let Some(environment) = isolated_test("recovery-home") else {
        return;
    };
    let directory = environment.root.join("files");
    fs::create_dir_all(directory.join("into")).unwrap();
    let note = directory.join("note");
    seeddesk_atomic_file::write(&note, b"kept").unwrap();
    let original = identity(&note);
    let mut window = Window::open(&environment.home, &directory, &environment.root);

    window.last_row("note");
    window.key(Key::F2, plain(), None);
    assert_eq!(window.dialog_title(), "Rename");
    assert!(matches!(
        window.app.dialog.as_ref().unwrap().kind,
        DialogKind::Rename { .. }
    ));
    window.type_text("renamed");
    window.key(Key::Enter, plain(), None);
    assert!(window.app.dialog.is_none());
    assert!(gone(&note));
    assert_eq!(identity(&directory.join("renamed")), original);
    assert_eq!(fs::read(directory.join("renamed")).unwrap(), b"kept");

    window.key(Key::Character, control(), Some("z"));
    assert!(gone(&directory.join("renamed")));
    assert_eq!(identity(&note), original);

    window.last_row("note");
    window.key(Key::Character, control(), Some("x"));
    assert_eq!(window.app.notice.text(), "Cut note — paste with Ctrl+V.");
    window.go(directory.join("into").to_str().unwrap());
    window.key(Key::Character, control(), Some("v"));
    assert!(gone(&note));
    assert_eq!(identity(&directory.join("into/note")), original);
    assert!(
        window.clipboard.is_none(),
        "a cut is spent once it is pasted"
    );
    window.key(Key::Character, control(), Some("z"));
    assert!(gone(&directory.join("into/note")));
    assert_eq!(identity(&note), original);

    window.go(directory.to_str().unwrap());
    window.move_to_trash("note");
    let trash = environment.home.join(".local/share/Trash");
    assert!(gone(&note));
    assert_eq!(identity(&trash.join("files/note")), original);
    let info = fs::read_to_string(trash.join("info/note.trashinfo")).unwrap();
    let lines: Vec<_> = info.lines().collect();
    assert_eq!(lines[0], "[Trash Info]");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("Path="))
            .collect::<Vec<_>>(),
        [&format!("Path={}", note.display()).as_str()],
        "the home Trash remembers the whole path"
    );

    window.open_trash_at("note");
    window.action(ContextMenuAction::Restore);
    assert_eq!(identity(&note), original);
    assert_eq!(fs::read(&note).unwrap(), b"kept");
    assert!(gone(&trash.join("files/note")));
    assert!(gone(&trash.join("info/note.trashinfo")));

    // A link to nothing is carried as the link, never followed.
    let links = directory.join("links");
    fs::create_dir_all(links.join("into")).unwrap();
    let link = links.join("link");
    std::os::unix::fs::symlink("missing", &link).unwrap();
    let dangling = identity(&link);
    window.go(links.to_str().unwrap());
    window.last_row("link");
    window.key(Key::Character, control(), Some("x"));
    assert_eq!(window.app.notice.text(), "Cut link — paste with Ctrl+V.");
    window.go(links.join("into").to_str().unwrap());
    window.key(Key::Character, control(), Some("v"));
    assert!(gone(&link));
    assert_eq!(identity(&links.join("into/link")), dangling);
    assert_eq!(
        fs::read_link(links.join("into/link")).unwrap(),
        Path::new("missing")
    );
    window.key(Key::Character, control(), Some("z"));
    assert!(gone(&links.join("into/link")));
    assert_eq!(identity(&link), dangling);

    window.go(links.to_str().unwrap());
    window.last_row("link");
    window.key(Key::Delete, shift(), None);
    assert_eq!(window.dialog_title(), "Permanently delete 1 item?");
    window.key(Key::Escape, plain(), None);
    assert!(window.app.dialog.is_none());
    assert_eq!(identity(&link), dangling);
    window.key(Key::Delete, shift(), None);
    assert_eq!(window.dialog_title(), "Permanently delete 1 item?");
    window.key(Key::Enter, plain(), None);
    assert!(
        window.app.dialog.is_none(),
        "{:?}",
        window.app.notice.text()
    );
    assert!(
        gone(&link),
        "the link itself is gone, not only what it named"
    );
    assert_eq!(identity(&note), original, "and nothing else was touched");
}

/// On Backspace, navigating to and reading the parent run on the worker, so rows still belong to
/// the child until the parent listing arrives and selection updates.
#[test]
fn backspace_chooses_the_folder_just_left_once_the_parent_is_read() {
    let Some(environment) = isolated_test("recovery-backspace") else {
        return;
    };
    let directory = environment.root.join("files");
    for name in ["a-first", "child", "z-last"] {
        fs::create_dir_all(directory.join(name)).unwrap();
    }
    let child = directory.join("child");
    seeddesk_atomic_file::write(child.join("inside.txt"), b"inside").unwrap();
    let mut window = Window::open_routed(&environment.home, &directory, &environment.root);
    window.app.fixture_checks_inline = false;
    window.go(child.to_str().unwrap());
    assert!(window.app.uses_listing_model());
    assert_eq!(window.row_named("inside.txt"), 0);

    window.key(Key::Backspace, plain(), None);
    assert_eq!(window.app.directory, directory);
    assert!(window.app.uses_listing_model());
    assert_eq!(window.app.selection_count(), 1);
    assert_eq!(
        window
            .app
            .selections()
            .next()
            .map(|entry| entry.path.clone()),
        Some(child.clone()),
        "coming up chooses the folder that was left"
    );
    assert_eq!(window.app.selected, Some(window.row_named("child")));
}

/// Only two links are looked at at once; every later one has its turn after
/// them, or the folder's links would keep refusing Trash as unread.
#[test]
fn every_link_of_a_folder_resolves_and_all_of_them_go_to_trash() {
    const LINKS: usize = 7;
    let Some(environment) = isolated_test("recovery-many-links") else {
        return;
    };
    let directory = environment.root.join("files");
    let elsewhere = environment.root.join("elsewhere");
    fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(&elsewhere, b"target").unwrap();
    for index in 0..LINKS {
        std::os::unix::fs::symlink(&elsewhere, directory.join(format!("link-{index}"))).unwrap();
    }
    let mut window = Window::open_routed(&environment.home, &environment.root, &environment.root);
    window.go(directory.to_str().unwrap());
    assert!(window.app.uses_listing_model());
    assert_eq!(window.app.row_count(), LINKS);
    while window
        .app
        .listing
        .shown
        .as_ref()
        .is_none_or(|shown| shown.summary.unverified != 0)
    {
        let event = window.next_event("the links", |event| {
            matches!(event, Event::ListingInputs(_) | Event::ListingReady(_))
        });
        window.app.worker_event(event);
        window.settle();
    }
    assert!((0..LINKS).all(|row| window.app.row(row).unwrap().facts_known()));

    window.key(Key::Character, control(), Some("a"));
    assert_eq!(window.app.selection_count(), LINKS);
    window.key(Key::Delete, plain(), None);
    assert_eq!(
        window.dialog_title(),
        format!("Move {LINKS} items to Trash?")
    );
    window.key(Key::Enter, plain(), None);
    assert!(
        window.app.dialog.is_none(),
        "{:?}",
        window.app.notice.text()
    );
    assert!((0..LINKS).all(|index| gone(&directory.join(format!("link-{index}")))));
    assert_eq!(fs::read(&elsewhere).unwrap(), b"target");
}

/// Nothing inside Trash can be moved to Trash, so plain Delete there asks to
/// delete the chosen item permanently, as Shift+Delete does: no keeps it, yes
/// removes it and what Trash remembered about it.
#[test]
fn plain_delete_inside_the_trash_asks_to_delete_permanently() {
    let Some(environment) = isolated_test("recovery-trash-delete") else {
        return;
    };
    let directory = environment.root.join("files");
    fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("note"), b"kept").unwrap();
    let mut window = Window::open(&environment.home, &directory, &environment.root);
    window.move_to_trash("note");
    let trash = environment.home.join(".local/share/Trash");
    assert!(trash.join("files/note").exists());

    window.open_trash_at("note");
    window.key(Key::Delete, plain(), None);
    let dialog = window.app.dialog.as_ref().expect("Delete asks first");
    assert!(matches!(dialog.kind, DialogKind::ConfirmPermanent { .. }));
    assert!(dialog.danger, "permanent deletion is the dangerous choice");
    window.key(Key::Escape, plain(), None);
    assert!(window.app.dialog.is_none());
    assert!(trash.join("files/note").exists(), "no keeps it");

    window.key(Key::Delete, plain(), None);
    assert!(matches!(
        window.app.dialog.as_ref().expect("Delete asks again").kind,
        DialogKind::ConfirmPermanent { .. }
    ));
    window.key(Key::Enter, plain(), None);
    assert!(
        window.app.dialog.is_none(),
        "{:?}",
        window.app.notice.text()
    );
    assert!(gone(&trash.join("files/note")));
    assert!(gone(&trash.join("info/note.trashinfo")));
}

/// Drops on Trash always move (never copy) with restore records; folders inside Trash are not drop
/// targets because files inside them would lack records and be lost on Empty Trash.
#[test]
fn files_dropped_on_the_trash_are_moved_to_trash_and_nothing_inside_it_takes_them() {
    let Some(environment) = isolated_test("recovery-trash-drop") else {
        return;
    };
    let directory = environment.root.join("files");
    fs::create_dir_all(directory.join("kept")).unwrap();
    let note = directory.join("note");
    let other = directory.join("other");
    seeddesk_atomic_file::write(&note, b"note").unwrap();
    seeddesk_atomic_file::write(&other, b"other").unwrap();
    let original = identity(&note);
    let trash = environment.home.join(".local/share/Trash");
    let mut window = Window::open(&environment.home, &directory, &environment.root);

    assert_eq!(
        window.drop_on(trash_place, DropAction::Copy, vec![other.clone()]),
        None,
        "nothing is copied to Trash"
    );
    assert!(other.exists());

    let owner = window
        .drop_on(trash_place, DropAction::Move, vec![note.clone()])
        .expect("the Trash takes the drop");
    assert_eq!(window.app.take_drop_receipt(), Some((owner, true)));
    assert!(gone(&note));
    assert_eq!(identity(&trash.join("files/note")), original);
    let info = fs::read_to_string(trash.join("info/note.trashinfo")).unwrap();
    assert!(
        info.lines()
            .any(|line| line == format!("Path={}", note.display())),
        "{info}"
    );

    let owner = window
        .drop_on(trash_place, DropAction::Move, vec![directory.join("kept")])
        .expect("the Trash takes a folder");
    assert_eq!(window.app.take_drop_receipt(), Some((owner, true)));
    window.open_trash_at("kept");
    let row = window.row_named("kept");
    let folder_row = |_: &App, layout: &layout::Layout| {
        layout
            .list
            .rows
            .iter()
            .find(|(_, drawn)| *drawn == row)
            .expect("the folder's row is drawn")
            .0
    };
    let layout = layout::compute(&window.app);
    let area = folder_row(&window.app, &layout);
    window.app.drag_moved(
        f64::from(area.x + area.width / 2),
        f64::from(area.centre_y()),
    );
    let target = window.app.drop_target().expect("the Trash takes files");
    assert!(target.trash() && target.mark.is_none(), "{target:?}");
    window.app.drag_left();

    let owner = window
        .drop_on(folder_row, DropAction::Move, vec![other.clone()])
        .expect("the Trash takes the drop");
    assert_eq!(window.app.take_drop_receipt(), Some((owner, true)));
    assert!(gone(&other));
    assert!(trash.join("files/other").exists());
    assert!(trash.join("info/other.trashinfo").exists());
    assert_eq!(
        fs::read_dir(trash.join("files/kept")).unwrap().count(),
        0,
        "nothing went into the kept folder"
    );
}

/// Cross-volume Trash uses the volume's own per-UID Trash and stores paths relative to the mount
/// root; Restore preserves the file and Empty Trash removes both file and record.
#[test]
fn a_file_on_another_volume_is_trashed_restored_and_emptied_on_that_volume() {
    let Some(environment) = isolated_test_on_a_volume("recovery-volume") else {
        return;
    };
    let volume = environment.volume.clone().expect("the test's own volume");
    fs::create_dir(volume.join("into")).unwrap();
    let note = volume.join("note");
    seeddesk_atomic_file::write(&note, b"volume").unwrap();
    let original = identity(&note);
    assert_ne!(
        original.0,
        identity(&environment.home).0,
        "the volume is another filesystem"
    );
    let account = fs::metadata("/proc/self").unwrap().uid();
    let trash = volume.join(format!(".Trash-{account}"));
    let home_trash = environment.home.join(".local/share/Trash");
    let mut window = Window::open(&environment.home, &volume, &environment.root);

    window.move_to_trash("note");
    assert!(gone(&note));
    assert_eq!(
        identity(&trash.join("files/note")),
        original,
        "the file stayed on its volume, moved rather than copied"
    );
    assert_eq!(fs::read(trash.join("files/note")).unwrap(), b"volume");
    let info = fs::read_to_string(trash.join("info/note.trashinfo")).unwrap();
    let lines: Vec<_> = info.lines().collect();
    assert_eq!(lines[0], "[Trash Info]");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("Path="))
            .collect::<Vec<_>>(),
        [&"Path=note"],
        "a volume's Trash remembers the path within the volume"
    );
    assert!(
        gone(&home_trash.join("files/note")),
        "nothing crossed to the home Trash"
    );
    let owner = fs::metadata(&trash).unwrap();
    assert_eq!(owner.uid(), account);
    assert_eq!(owner.mode() & 0o777, 0o700, "the volume's Trash is private");

    window.open_trash_at("note");
    window.action(ContextMenuAction::Restore);
    assert_eq!(identity(&note), original);
    assert!(gone(&trash.join("files/note")));
    assert!(gone(&trash.join("info/note.trashinfo")));

    window.go(volume.to_str().unwrap());
    window.move_to_trash("note");
    assert_eq!(identity(&trash.join("files/note")), original);
    window.open_trash_at("note");
    window.action(ContextMenuAction::EmptyTrash);
    assert_eq!(window.dialog_title(), "Empty Trash?");
    assert!(window.app.dialog.as_ref().unwrap().danger);
    window.key(Key::Escape, plain(), None);
    assert!(window.app.dialog.is_none());
    assert_eq!(
        identity(&trash.join("files/note")),
        original,
        "no empties nothing"
    );
    window.action(ContextMenuAction::EmptyTrash);
    assert_eq!(window.dialog_title(), "Empty Trash?");
    window.key(Key::Enter, plain(), None);
    assert!(
        window.app.dialog.is_none(),
        "{:?}",
        window.app.notice.text()
    );
    assert!(gone(&trash.join("files/note")));
    assert!(gone(&trash.join("info/note.trashinfo")));
    assert_eq!(window.app.row_count(), 0, "the Trash is drawn empty");
}

/// The Trash is read on the worker thread, so a window can stand in it before
/// its list has arrived. Its place is drawn as where the window is at once,
/// and no item is drawn as chosen until there is one to choose.
#[test]
fn the_trash_is_drawn_as_where_the_window_is_before_and_after_its_list_arrives() {
    let Some(environment) = isolated_test("recovery-trash-paint") else {
        return;
    };
    let directory = environment.root.join("files");
    fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("note"), b"kept").unwrap();
    let mut window = Window::open(&environment.home, &directory, &environment.root);
    window.move_to_trash("note");

    window.app.go(Path::new(crate::trash::VIEW));
    let request = window
        .app
        .take_request_matching("TrashList", |request| match request {
            Request::TrashList { request } => Some(request),
            _ => None,
        });
    assert_eq!(window.app.row_count(), 0, "nothing is listed yet");
    let pixels = render_pixels(&window.app, false);
    let layout = layout::compute(&window.app);
    let place = trash_place(&window.app, &layout);
    assert_eq!(
        pixel_at(&pixels, &window.app, place.x + 8, place.centre_y()),
        theme::row_selected()
    );
    assert!(
        !carries_colour(
            &pixels,
            &window.app,
            layout.list.body,
            theme::row_selected()
        ),
        "no item is drawn as chosen before the list arrives"
    );

    window
        .app
        .trash_listed(request, crate::trash::list_under(&environment.root));
    window.settle();
    assert_eq!(window.app.row_count(), 1);
    assert_trash_drawn_with(&window.app, "note");
    assert!(matches!(
        window.app.row(0).unwrap().path.parent(),
        Some(parent) if parent.ends_with("Trash/files")
    ));
}

/// The operations a person starts with Ctrl+C or Ctrl+X and Ctrl+V, with the answers given to
/// what they meet.
fn paste_over(window: &mut Window, from: &Path, into: &Path, cut: bool, answers: &[Reply]) {
    window.go(from.to_str().unwrap());
    window.key(Key::Character, control(), Some("a"));
    window.key(Key::Character, control(), Some(if cut { "x" } else { "c" }));
    window.go(into.to_str().unwrap());
    window.answers = answers.iter().copied().collect();
    window.key(Key::Character, control(), Some("v"));
    assert!(
        window.answers.is_empty(),
        "{:?} were not asked for",
        window.answers
    );
    assert!(
        !window.app.file_operation_pending() && window.app.busy.is_none(),
        "the operation is over"
    );
}

fn in_trash(home: &Path) -> usize {
    crate::trash::list_under(home).items.len()
}

#[test]
fn a_paste_over_taken_names_is_answered_from_the_keys_and_undone_whole() {
    let Some(environment) = isolated_test("window-conflict") else {
        return;
    };
    let home = &environment.home;
    let (from, into) = (home.join("from"), home.join("into"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&into).unwrap();
    let write = |path: PathBuf, words: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, words).unwrap();
    };
    let read = |path: PathBuf| fs::read_to_string(path).unwrap();
    for name in ["a.txt", "b.txt"] {
        write(from.join(name), "new");
        write(into.join(name), "old");
    }
    let mut window = Window::open(home, home, home);

    // Copying over: Enter alone changes nothing that is there.
    paste_over(
        &mut window,
        &from,
        &into,
        false,
        &[Reply::All(Choice::Skip)],
    );
    assert!(!window.app.undo_available);
    assert_eq!(
        window.app.notice.text(),
        "2 items were left out because their names are taken."
    );
    assert_eq!(fs::read_dir(&into).unwrap().count(), 2);

    paste_over(
        &mut window,
        &from,
        &into,
        false,
        &[Reply::All(Choice::Replace)],
    );
    assert_eq!(
        (read(into.join("a.txt")), in_trash(home)),
        ("new".into(), 2)
    );
    assert!(window.app.undo_available);
    assert!(window.app.notice.text().contains("Undo: Ctrl+Z"));
    window.key(Key::Character, control(), Some("z"));
    assert_eq!(read(into.join("a.txt")), "old");
    assert_eq!(read(into.join("b.txt")), "old");
    assert_eq!(read(from.join("a.txt")), "new");
    assert!(!window.app.undo_available);

    // Moving: one replaced, one beside it under a number, and both taken back in one step.
    paste_over(
        &mut window,
        &from,
        &into,
        true,
        &[Reply::One(Choice::Replace), Reply::One(Choice::KeepBoth)],
    );
    assert_eq!(fs::read_dir(&from).unwrap().count(), 0);
    assert_eq!(read(into.join("a.txt")), "new");
    assert_eq!(read(into.join("b.txt")), "old");
    assert_eq!(read(into.join("b (2).txt")), "new");
    window.key(Key::Character, control(), Some("z"));
    assert_eq!(read(into.join("a.txt")), "old");
    assert_eq!(read(from.join("a.txt")), "new");
    assert_eq!(read(from.join("b.txt")), "new");
    assert!(gone(&into.join("b (2).txt")));

    // Escape at the second question keeps the first answer's work and stops there, with no
    // further dialog about what the person just did themselves.
    paste_over(
        &mut window,
        &from,
        &into,
        false,
        &[Reply::One(Choice::KeepBoth), Reply::Escape],
    );
    assert!(window.app.dialog.is_none());
    assert!(!gone(&into.join("a (copy).txt")) && gone(&into.join("b (copy).txt")));
    assert!(
        window.app.notice.text().contains("1 of 2"),
        "{}",
        window.app.notice.text()
    );

    // Pasting in place asks nothing.
    window.go(from.to_str().unwrap());
    window.last_row("b.txt");
    window.key(Key::Character, control(), Some("c"));
    window.key(Key::Character, control(), Some("v"));
    assert_eq!(read(from.join("b (copy).txt")), "new");
}

#[test]
fn pasted_folders_merge_with_the_files_inside_asked_about_apart() {
    let Some(environment) = isolated_test("window-conflict-merge") else {
        return;
    };
    let home = &environment.home;
    let (from, into) = (home.join("from"), home.join("into"));
    let write = |path: PathBuf, words: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, words).unwrap();
    };
    for (path, words) in [("album/one", "new"), ("album/deep/two", "new")] {
        write(from.join(path), words);
        write(into.join(path), "old");
    }
    let read = |path: PathBuf| fs::read_to_string(path).unwrap();
    let mut window = Window::open(home, home, home);
    for cut in [false, true] {
        paste_over(
            &mut window,
            &from,
            &into,
            cut,
            &[Reply::All(Choice::Merge), Reply::All(Choice::Replace)],
        );
        assert_eq!(read(into.join("album/one")), "new");
        assert_eq!(read(into.join("album/deep/two")), "new");
        assert_eq!(gone(&from.join("album")), cut);
        window.key(Key::Character, control(), Some("z"));
        assert_eq!(
            read(into.join("album/one")),
            "old",
            "{}",
            window.app.notice.text()
        );
        assert_eq!(read(into.join("album/deep/two")), "old");
        assert_eq!(read(from.join("album/deep/two")), "new");
        assert!(!window.app.undo_available);
    }
}

/// File Explorer's own lanes: opening a folder of the sidebar, listing Trash and starting a
/// program answer while the file worker stands at a question, which is as busy as it gets.
#[test]
fn light_work_is_answered_while_a_transfer_holds_the_file_worker() {
    let Some(environment) = isolated_test("window-conflict-lanes") else {
        return;
    };
    let home = &environment.home;
    let (from, into) = (home.join("from"), home.join("into"));
    for (folder, words) in [(&from, "new"), (&into, "old")] {
        fs::create_dir(folder).unwrap();
        seeddesk_atomic_file::write(folder.join("a.txt"), words).unwrap();
    }
    let (event, events) = mpsc::channel();
    let event = std::sync::Mutex::new(event);
    let requests = worker::spawn(move |found| event.lock().unwrap().send(found).is_ok());
    let wait = |wanted: &dyn Fn(&Event) -> bool| loop {
        let event = events
            .recv_timeout(WORKER_HANG_GUARD)
            .expect("the worker answers");
        if wanted(&event) {
            return event;
        }
    };
    let mut app = App::fixture(Text::new().unwrap(), home.clone(), into.clone());
    app.ask(Request::Copy {
        from: from.join("a.txt"),
        into: into.clone(),
    });
    let operation = app
        .take_requests()
        .into_iter()
        .find(|request| matches!(request, Request::FileOperation(_)))
        .expect("the copy is admitted");
    requests.send(operation).unwrap();
    let asked = wait(
        &|event| matches!(event, Event::FileOperation { event, .. } if matches!(**event, Event::Conflict(_))),
    );

    // The worker stands at its question from here on, and everything below is still answered.
    for request in [
        Request::ListDirectory {
            owner: ListOwner::Tree,
            request: 71,
            path: home.clone(),
        },
        Request::TrashList { request: 72 },
        Request::Run {
            path: home.join("not there"),
            activation_token: None,
        },
        Request::Open {
            path: home.join("not there"),
            activation_token: None,
            checks: crate::open_file::Checks::default(),
        },
    ] {
        requests.send(request).unwrap();
    }
    let mut answered = [false; 4];
    while answered != [true; 4] {
        match wait(&|event| {
            matches!(
                event,
                Event::DirectoryListed { request: 71, .. }
                    | Event::TrashListed { request: 72, .. }
                    | Event::Done(_)
                    | Event::CouldNotOpen { .. }
            )
        }) {
            Event::DirectoryListed { entries, .. } => {
                let entries = entries.unwrap().entries;
                assert!(entries.iter().any(|entry| entry.name == "into"));
                answered[0] = true;
            }
            Event::TrashListed { .. } => answered[1] = true,
            Event::Done(outcome) => {
                assert!(outcome.failed);
                answered[2] = true;
            }
            _ => answered[3] = true,
        }
    }
    assert_eq!(fs::read(into.join("a.txt")).unwrap(), b"old");

    // A window that goes away with the question open stops the copy rather than holding it.
    drop(app);
    drop(asked);
    let Event::FileOperation { event, .. } = wait(
        &|event| matches!(event, Event::FileOperation { event, .. } if matches!(**event, Event::Done(_))),
    ) else {
        unreachable!();
    };
    assert!(matches!(*event, Event::Done(outcome) if outcome.failed));
    assert_eq!(fs::read(into.join("a.txt")).unwrap(), b"old");
}
