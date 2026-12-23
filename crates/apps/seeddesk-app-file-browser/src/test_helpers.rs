//! Shared `#[cfg(test)]` harnesses, builders, and input/inspection helpers
//! across `seeddesk-app-file-browser`'s test suite.

pub use crate::test_support::Directory;

use crate::app::{
    App, ContextMenuAction, DeviceOperation, DialogKind, FileOperation, ListOwner, MenuAbout,
    Outcome, Request,
};
use crate::canvas::Canvas;
use crate::chooser::{self, Chooser, Purpose as ChooserPurpose};
use crate::file_search::Coverage;
use crate::file_search_worker::Command as SearchCommand;
use crate::files::{self, Entry, Facts, Kind};
use crate::geom::Rect;
use crate::gvfs_protocol as gvfs;
use crate::keys::Key;
use crate::layout;
use crate::listing_worker::{self, Command as ListingCommand};
use crate::network_locations_protocol as net_wire;
use crate::open_with::{Program, ProgramKind, Programs};
use crate::removable_devices_protocol as dev_wire;
use crate::text::Text;
use crate::widget::{Hierarchy, WidgetInspectionPayload, WidgetNode};
use crate::worker::Event as WorkerEvent;
use seeddesk_app_ui::inventory::{Inventory, Node};
use seeddesk_ui::TextFieldModifiers;
use std::fs;
use std::path::{Path, PathBuf};

pub fn plain() -> TextFieldModifiers {
    TextFieldModifiers::default()
}

pub fn control() -> TextFieldModifiers {
    TextFieldModifiers {
        control: true,
        ..TextFieldModifiers::default()
    }
}

pub fn shift() -> TextFieldModifiers {
    TextFieldModifiers {
        shift: true,
        ..TextFieldModifiers::default()
    }
}

pub fn alt() -> TextFieldModifiers {
    TextFieldModifiers {
        alt: true,
        ..TextFieldModifiers::default()
    }
}

pub fn control_shift() -> TextFieldModifiers {
    TextFieldModifiers {
        shift: true,
        control: true,
        ..TextFieldModifiers::default()
    }
}

#[track_caller]
pub fn fixture_app(root: &Path) -> App {
    fixture_app_at(root, root)
}

/// Opening a window asks for the machine's disks; a test watches for what it
/// asks for itself.
#[track_caller]
pub fn fixture_app_at(home: &Path, start: &Path) -> App {
    let mut app = App::fixture(
        Text::new().expect("the font"),
        home.to_owned(),
        start.to_owned(),
    );
    app.take_requests();
    app
}

#[track_caller]
pub fn new_app(root: &Path) -> App {
    let mut app = raw_app(root, root);
    app.take_requests();
    app
}

#[track_caller]
pub fn raw_app(home: &Path, start: &Path) -> App {
    App::new(
        Text::new().expect("the font"),
        home.to_owned(),
        start.to_owned(),
    )
}

#[track_caller]
pub fn new_dir_app(category: &str) -> (Directory, App) {
    let dir = Directory::new(category);
    let app = new_app(&dir.path);
    (dir, app)
}

#[track_caller]
pub fn dir_app(category: &str) -> (Directory, App) {
    let dir = Directory::new(category);
    let app = fixture_app(&dir.path);
    (dir, app)
}

#[track_caller]
pub fn seeded_app(category: &str, dirs: &[&str], files: &[(&str, &[u8])]) -> (Directory, App) {
    let dir = Directory::new(category);
    for folder in dirs {
        fs::create_dir_all(dir.join(folder)).expect("a folder");
    }
    for (name, bytes) in files {
        dir.write(name, bytes);
    }
    let app = fixture_app(&dir.path);
    (dir, app)
}

#[track_caller]
pub fn sample_app(category: &str) -> (Directory, App) {
    seeded_app(
        category,
        &["Bilder"],
        &[
            ("notes.txt", b"hello"),
            ("archive.tar", b"0123456789"),
            (".hidden", b""),
        ],
    )
}

#[track_caller]
pub fn new_chooser(purpose: ChooserPurpose, root: &Path) -> Chooser {
    Chooser::new(
        Text::new().expect("the font"),
        purpose,
        root.to_owned(),
        root.to_owned(),
    )
}

#[track_caller]
pub fn entry_of(path: PathBuf, kind: Kind, size: u64) -> Entry {
    let name = path
        .file_name()
        .expect("entry path has a file name")
        .to_string_lossy()
        .into_owned();
    Entry {
        path,
        name,
        kind,
        link: false,
        size,
        total: None,
        modified: None,
        preview_revision: None,
        executable: false,
        facts: Facts::Known,
    }
}

#[track_caller]
pub fn file_entry(root: &Path, relative: impl AsRef<Path>) -> Entry {
    entry_of(root.join(relative), Kind::File, 1)
}

pub fn outcome(message: impl Into<String>, failed: bool) -> Outcome {
    Outcome {
        failed,
        message: message.into(),
        ..Outcome::default()
    }
}

pub fn measured_entry(
    path: PathBuf,
    bytes: u64,
    items: u64,
    done: bool,
    generation: u64,
) -> crate::sizes::Measured {
    crate::sizes::Measured {
        path,
        bytes,
        items,
        done,
        complete: done,
        remembered: false,
        generation,
    }
}

pub fn made_preview(
    stamp: crate::app::Stamp,
    generation: u64,
    preview: crate::preview::Preview,
) -> crate::preview::Made {
    crate::preview::Made {
        stamp,
        preview,
        generation,
        original: None,
        look: false,
        whole: true,
    }
}

pub fn connection(
    id: impl Into<String>,
    name: impl Into<String>,
    state: net_wire::State,
) -> net_wire::Connection {
    net_wire::Connection {
        location: net_wire::Location {
            id: id.into(),
            name: name.into(),
            server: "fixture".into(),
            folder: String::new(),
            read_only: false,
            on_session_start: false,
        },
        state,
        local_path: PathBuf::from("/fixture"),
        mount_identity: None,
        native: None,
        detail: String::new(),
        question: None,
    }
}

pub fn network_reply(connections: Vec<net_wire::Connection>) -> net_wire::Reply {
    net_wire::Reply {
        connections,
        ..net_wire::Reply::default()
    }
}

pub fn test_drive(service: &str, hardware: &str, title: impl Into<String>) -> dev_wire::Drive {
    dev_wire::Drive {
        attachment: dev_wire::Attachment::new(service, hardware, 1),
        title: title.into(),
        detail: "16 GB · USB".into(),
        size: 16_000_000_000,
        detachable: true,
        media_removable: false,
        ejectable: false,
        can_power_off: true,
        media_available: true,
        sibling_id: String::new(),
        connection_bus: "usb".into(),
        seat: "seat0".into(),
        eligible: true,
        activity: None,
        failure: None,
        image: None,
    }
}

pub fn test_volume(
    service: &str,
    hardware: &str,
    drive: &dev_wire::Attachment,
    title: impl Into<String>,
    state: dev_wire::VolumeState,
) -> dev_wire::Volume {
    dev_wire::Volume {
        attachment: dev_wire::Attachment::new(service, hardware, 1),
        drive: drive.clone(),
        title: title.into(),
        detail: "16 GB · vfat".into(),
        state,
        mount_point: None,
        filesystem: Some("vfat".into()),
        size: 16_000_000_000,
        read_only: false,
        eligible: true,
        carries_the_system: false,
        configured: false,
        activity: None,
        failure: None,
        image_source: None,
        unlock_declined: false,
    }
}

pub fn device_snapshot(
    service: &str,
    revision: u64,
    drives: Vec<dev_wire::Drive>,
    volumes: Vec<dev_wire::Volume>,
) -> dev_wire::Snapshot {
    dev_wire::Snapshot {
        service: service.to_owned(),
        revision,
        management: Some(dev_wire::Management::Available),
        drives,
        volumes,
        ..dev_wire::Snapshot::default()
    }
}

pub fn device_reply(snapshot: dev_wire::Snapshot) -> Result<dev_wire::Reply, String> {
    Ok(dev_wire::Reply {
        snapshot,
        ..dev_wire::Reply::default()
    })
}

pub fn rebind_device_service(snapshot: &mut dev_wire::Snapshot, service: &str) {
    snapshot.service = service.to_owned();
    for drive in &mut snapshot.drives {
        drive.attachment.service = service.to_owned();
    }
    for volume in &mut snapshot.volumes {
        volume.attachment.service = service.to_owned();
        volume.drive.service = service.to_owned();
    }
}

pub fn gvfs_handle(service: &str, id: char, epoch: u64) -> gvfs::Handle {
    gvfs::Handle {
        service: service.to_owned(),
        id: id.to_string().repeat(32),
        epoch,
    }
}

pub fn gvfs_capabilities() -> gvfs::Capabilities {
    gvfs::Capabilities {
        native_list: true,
        native_pull: true,
        stream_read: Some(true),
        read_only_projection: true,
    }
}

pub fn open_with_program(
    kind: ProgramKind,
    id: &str,
    name: &str,
    takes_file: bool,
    default: bool,
) -> Program {
    Program {
        kind,
        program: id.to_owned(),
        name: name.to_owned(),
        detail: format!("{name} detail"),
        claims: default,
        takes_file,
        default,
    }
}

pub fn search_batch_event(
    generation: u64,
    entries: Vec<Entry>,
    complete: bool,
    first: bool,
) -> WorkerEvent {
    let count = entries.len() as u64;
    WorkerEvent::SearchBatch {
        generation,
        entries,
        pruned: Vec::new(),
        coverage: Coverage {
            matches: count,
            examined: count,
            ..Default::default()
        },
        complete,
        first,
    }
}

pub fn directory_listed_event(
    request: u64,
    path: PathBuf,
    entries: Result<files::Listing, String>,
) -> WorkerEvent {
    WorkerEvent::DirectoryListed {
        request,
        path,
        entries,
    }
}

pub fn german_preferences() -> crate::regional::Preferences {
    crate::regional::Preferences {
        language: crate::regional::Language::German,
        ..crate::regional::Preferences::default()
    }
}

#[track_caller]
pub fn run_worker_requests(requests: impl IntoIterator<Item = Request>) -> Vec<WorkerEvent> {
    use std::sync::{mpsc, Arc, Mutex};
    let (send, receiver) = mpsc::channel();
    let events = Arc::new(Mutex::new(Vec::new()));
    for request in requests {
        match request {
            Request::InspectProperties(command) => command.run(&|found| {
                events.lock().unwrap().push(WorkerEvent::Properties(found));
                true
            }),
            request => match crate::worker::check_answer(request) {
                Ok(answer) => events.lock().unwrap().push(answer),
                Err(request) => send.send(request).unwrap(),
            },
        }
    }
    drop(send);
    let seen = Arc::clone(&events);
    crate::worker::run(&receiver, &move |event| {
        seen.lock().unwrap().push(event);
        true
    });
    let collected = std::mem::take(&mut *events.lock().unwrap());
    collected
}

impl App {
    pub fn layout_now(&self) -> layout::Layout {
        layout::compute(self)
    }

    pub fn row_names(&self) -> Vec<String> {
        self.rows().map(|entry| entry.name.clone()).collect()
    }

    pub fn selected_names(&self) -> Vec<String> {
        self.selections().map(|entry| entry.name.clone()).collect()
    }

    #[track_caller]
    pub fn entry_named(&self, name: &str) -> &Entry {
        (0..self.row_count())
            .filter_map(|index| self.row(index))
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    #[track_caller]
    pub fn row_rect(&self, index: usize) -> Rect {
        layout::compute(self)
            .list
            .rows
            .iter()
            .find(|(_, shown)| *shown == index)
            .map(|(rect, _)| *rect)
            .unwrap_or_else(|| panic!("row {index} is not on screen"))
    }

    #[track_caller]
    pub fn row_index_of(&self, name: &str) -> usize {
        self.rows()
            .position(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    #[track_caller]
    pub fn row_of_name(&self, name: &str) -> (usize, Rect) {
        let index = self.row_index_of(name);
        (index, self.row_rect(index))
    }

    pub fn hover_rect(&mut self, area: Rect) -> bool {
        self.pointer_moved(f64::from(area.centre_x()), f64::from(area.centre_y()))
    }

    pub fn click_point(&mut self, x: f64, y: f64, time: u32) {
        self.pointer_moved(x, y);
        self.press();
        self.release(time);
    }

    pub fn click_rect(&mut self, area: Rect, time: u32) {
        self.click_point(f64::from(area.centre_x()), f64::from(area.centre_y()), time);
    }

    #[track_caller]
    pub fn click_row(&mut self, index: usize, modifiers: TextFieldModifiers, time: u32) {
        let row = self.row_rect(index);
        self.pointer_moved(f64::from(row.x + 40), f64::from(row.centre_y()));
        self.press_with_modifiers(modifiers);
        self.release(time);
        self.finish_fixture_listing();
    }

    #[track_caller]
    pub fn open_entry_menu(&mut self, name: &str) -> usize {
        let (index, rect) = self.row_of_name(name);
        self.pointer_moved(f64::from(rect.x + 40), f64::from(rect.centre_y()));
        assert!(self.secondary_press());
        assert_eq!(
            self.context_menu.map(|menu| menu.about),
            Some(MenuAbout::Entry(index))
        );
        index
    }

    #[track_caller]
    pub fn press_menu_row(&mut self, action: ContextMenuAction) {
        let row = layout::compute(self)
            .context_menu
            .expect("a menu")
            .choices()
            .into_iter()
            .find(|(_, found, _)| *found == action)
            .expect("the row is offered")
            .0;
        self.click_point(f64::from(row.centre_x()), f64::from(row.centre_y()), 100);
        self.finish_fixture_listing();
    }

    pub fn press_key(&mut self, key: Key) -> bool {
        self.key(key, plain(), None)
    }

    pub fn press_key_mod(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        self.key(key, modifiers, None)
    }

    pub fn press_char(&mut self, modifiers: TextFieldModifiers, text: &str) -> bool {
        self.key(Key::Character, modifiers, Some(text))
    }

    pub fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.key(Key::Character, plain(), Some(&character.to_string()));
            self.finish_fixture_listing();
        }
    }

    #[track_caller]
    pub fn take_request_matching<T>(
        &mut self,
        what: &str,
        mut matcher: impl FnMut(Request) -> Option<T>,
    ) -> T {
        let mut seen = Vec::new();
        for request in self.take_requests() {
            let summary = format!("{request:?}");
            if let Some(found) = matcher(request) {
                return found;
            }
            seen.push(summary);
        }
        panic!("expected request matching {what}, got {seen:?}")
    }

    pub fn take_requests_matching<T>(
        &mut self,
        matcher: impl FnMut(Request) -> Option<T>,
    ) -> Vec<T> {
        self.take_requests()
            .into_iter()
            .filter_map(matcher)
            .collect()
    }

    pub fn has_request(&mut self, pred: impl FnMut(&Request) -> bool) -> bool {
        self.take_requests().iter().any(pred)
    }

    #[track_caller]
    pub fn take_file_op(&mut self) -> FileOperation {
        self.take_request_matching("Request::FileOperation", |request| match request {
            Request::FileOperation(operation) => Some(operation),
            _ => None,
        })
    }

    #[track_caller]
    pub fn take_admitted_file_request(&mut self) -> Request {
        self.take_file_op().into_parts().1
    }

    #[track_caller]
    pub fn take_list_request(&mut self) -> (u64, PathBuf) {
        self.take_request_matching("Request::ListDirectory", |request| match request {
            Request::ListDirectory { request, path, .. } => Some((request, path)),
            _ => None,
        })
    }

    #[track_caller]
    pub fn take_tree_list_request(&mut self) -> (u64, PathBuf) {
        self.take_request_matching("tree Request::ListDirectory", |request| match request {
            Request::ListDirectory {
                owner: ListOwner::Tree,
                request,
                path,
            } => Some((request, path)),
            _ => None,
        })
    }

    #[track_caller]
    pub fn take_listing_command(&mut self) -> ListingCommand {
        self.take_request_matching("Request::Listing", |request| match request {
            Request::Listing(slot) => slot.take(),
            _ => None,
        })
    }

    #[track_caller]
    pub fn take_search_start(&mut self) -> (u64, PathBuf) {
        self.take_request_matching("Request::Search(Command::Start)", |request| match request {
            Request::Search(SearchCommand::Start {
                generation, root, ..
            }) => Some((generation, root)),
            _ => None,
        })
    }

    #[track_caller]
    pub fn take_device_op(&mut self) -> DeviceOperation {
        self.take_request_matching("Request::DeviceOperation", |request| match request {
            Request::DeviceOperation(operation) => Some(operation),
            _ => None,
        })
    }

    /// The requests a test is watching for, without disk-space bookkeeping or
    /// listing cancellations, unwrapping admitted file operations.
    pub fn work_requests(&mut self) -> Vec<Request> {
        self.finish_fixture_listing();
        self.take_requests()
            .into_iter()
            .filter(|request| {
                !matches!(
                    request,
                    Request::CancelMainListing
                        | Request::Space { .. }
                        | Request::SpaceMeasured { .. }
                )
            })
            .map(|request| match request {
                Request::FileOperation(operation) => operation.into_parts().1,
                request => request,
            })
            .collect()
    }

    pub fn deliver_removable(&mut self, snapshot: dev_wire::Snapshot) -> bool {
        self.removable_read(device_reply(snapshot))
    }

    /// The rows a later list can move are withheld for half a second after
    /// every observation; these tests are about the settled sidebar.
    pub fn deliver_network_settled(&mut self, connections: Vec<net_wire::Connection>) {
        self.network.received(Ok(network_reply(connections)));
        self.network.assume_settled();
    }

    #[track_caller]
    pub fn open_with_dialog_with(&mut self, name: &str, programs: Programs) -> PathBuf {
        self.open_entry_menu(name);
        self.press_menu_row(ContextMenuAction::OpenWith);
        let path = match self.dialog.as_ref().map(|dialog| &dialog.kind) {
            Some(DialogKind::OpenWith { path }) => path.clone(),
            other => panic!("Open with… must open its dialog, got {other:?}"),
        };
        let requests = self.take_requests();
        let [Request::OpenWithProgramsOwned {
            request,
            path: asked,
        }] = requests.as_slice()
        else {
            panic!("one owned Open With query, got {requests:?}");
        };
        assert_eq!(asked, &path);
        assert!(self.open_with_programs_owned(*request, &path, Ok(programs)));
        path
    }
}

impl Chooser {
    pub fn click_rect(&mut self, area: Rect, time: u32) -> chooser::Outcome {
        self.pointer_moved(Some((area.centre_x(), area.centre_y())));
        self.press();
        self.release(time)
    }

    pub fn double_click_rect(&mut self, area: Rect) -> (chooser::Outcome, chooser::Outcome) {
        self.pointer_moved(Some((area.centre_x(), area.centre_y())));
        self.press();
        let first = self.release(1);
        self.press();
        let second = self.release(50);
        (first, second)
    }

    pub fn press_key(&mut self, key: Key) -> chooser::Outcome {
        self.key(key, plain(), None)
    }

    pub fn press_char(&mut self, modifiers: TextFieldModifiers, text: &str) -> chooser::Outcome {
        self.key(Key::Character, modifiers, Some(text))
    }

    pub fn deliver_listed(
        &mut self,
        request: u64,
        path: PathBuf,
        entries: Result<files::Listing, String>,
    ) -> bool {
        self.worker_event(directory_listed_event(request, path, entries))
    }

    #[track_caller]
    pub fn take_listing_command(&mut self) -> ListingCommand {
        self.take_requests()
            .into_iter()
            .find_map(|request| match request {
                Request::Listing(commands) => commands.take(),
                _ => None,
            })
            .expect("a queued listing command")
    }

    #[track_caller]
    pub fn deliver_listing_command(&mut self, command: ListingCommand) {
        let response = listing_worker::execute(&command, &|| false).unwrap();
        command.replies.replace(response);
        self.worker_event(WorkerEvent::ListingReady(command.replies));
    }

    #[track_caller]
    pub fn run_listing_command(&mut self) {
        let command = self.take_listing_command();
        self.deliver_listing_command(command);
    }

    #[track_caller]
    pub fn drive_listing(&mut self) {
        loop {
            let mut ran = false;
            for request in self.browser.take_requests() {
                if let Request::Listing(slot) = request {
                    if let Some(command) = slot.take() {
                        self.deliver_listing_command(command);
                        ran = true;
                    }
                }
            }
            if !ran {
                break;
            }
        }
    }

    pub fn default_inventory(&self) -> Inventory {
        chooser::inspect::inventory(self, 128, |x, y| {
            let mut hierarchy = Hierarchy::new();
            chooser::inspect::nodes(self, &mut hierarchy, x, y);
            hierarchy.finish(x, y)
        })
    }
}

#[track_caller]
pub fn render_pixels(app: &App, keep_png: bool) -> Vec<u32> {
    let width = usize::try_from(app.width).expect("a window width");
    let height = usize::try_from(app.height).expect("a window height");
    let mut bytes = vec![0_u8; width * height * 4];
    {
        let mut canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        crate::paint::frame(&mut canvas, app);
    }
    if keep_png {
        crate::frame_png::keep(&bytes, app.width, app.height, 1);
    }
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect()
}

#[track_caller]
pub fn pixel_at(pixels: &[u32], app: &App, x: i32, y: i32) -> u32 {
    let width = usize::try_from(app.width).expect("a window width");
    let index = usize::try_from(y).expect("a row") * width + usize::try_from(x).expect("a column");
    pixels[index]
}

#[track_caller]
pub fn ink_count(pixels: &[u32], app: &App, area: Rect, background: u32) -> usize {
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .filter(|(x, y)| pixel_at(pixels, app, *x, *y) != background)
        .count()
}

#[track_caller]
pub fn carries_colour(pixels: &[u32], app: &App, area: Rect, colour: u32) -> bool {
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .any(|(x, y)| pixel_at(pixels, app, x, y) == colour)
}

#[track_caller]
pub fn pixel_patch(pixels: &[u32], app: &App, area: Rect) -> Vec<u32> {
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .map(|(x, y)| pixel_at(pixels, app, x, y))
        .collect()
}

pub fn rect_centre(rect: Rect) -> (f64, f64) {
    (f64::from(rect.centre_x()), f64::from(rect.centre_y()))
}

#[track_caller]
pub fn payload_at(app: &App, rect: Rect) -> WidgetInspectionPayload {
    let (x, y) = rect_centre(rect);
    crate::inspect::payload(app, x, y).expect("an answer")
}

#[track_caller]
pub fn leaf_at(app: &App, rect: Rect) -> WidgetNode {
    payload_at(app, rect)
        .nodes
        .pop()
        .expect("the innermost node")
}

#[track_caller]
pub fn control_node<'a>(inventory: &'a Inventory, id: &str) -> &'a Node {
    let mut found = inventory
        .nodes
        .iter()
        .filter(|node| node.control_id.as_deref() == Some(id));
    let node = found.next().unwrap_or_else(|| panic!("missing {id}"));
    assert!(found.next().is_none(), "{id} must identify one control");
    node
}

#[track_caller]
pub fn find_node<'a>(
    inventory: &'a Inventory,
    mut pred: impl FnMut(&Node) -> bool,
    what: &str,
) -> &'a Node {
    inventory
        .nodes
        .iter()
        .find(|node| pred(node))
        .unwrap_or_else(|| panic!("{what} is missing from {inventory:?}"))
}

pub fn sweep_grid(
    width: i32,
    height: i32,
    step_x: usize,
    step_y: usize,
    mut f: impl FnMut(f64, f64),
) {
    for y in (0..height).step_by(step_y) {
        for x in (0..width).step_by(step_x) {
            f(f64::from(x), f64::from(y));
        }
    }
}

pub struct TestShellBrowser(pub App);

impl crate::shell::Application for TestShellBrowser {
    fn commands(&self, _: crate::shell::WindowId) -> crate::commands::Table<u32> {
        self.0.command_table()
    }

    fn command(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        action: u32,
    ) -> bool {
        self.0.window_command(action).0
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: crate::shell::WindowId) -> Self::Fields<'_> {
        &mut self.0
    }

    fn paint(&mut self, _: crate::shell::WindowId, frame: &mut crate::shell::Frame<'_>) {
        crate::paint::frame(&mut frame.canvas(), &self.0);
    }

    fn resized(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        width: i32,
        height: i32,
    ) {
        self.0.resized(width, height);
    }

    fn key(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        key: &crate::shell::Key<'_>,
    ) -> bool {
        let Some((named, text)) = key.pressed() else {
            return false;
        };
        self.0.key(named, key.modifiers, text.as_deref())
    }

    fn pointer(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        event: &crate::shell::PointerEvent,
    ) -> bool {
        use crate::shell::PointerEventKind;
        self.0.pointer_moved(event.position.0, event.position.1);
        match event.kind {
            PointerEventKind::Press { .. } => self.0.press(),
            PointerEventKind::Release { time, .. } => self.0.release(time),
            PointerEventKind::Leave { .. } => self.0.pointer_left(),
            _ => true,
        }
    }
}
