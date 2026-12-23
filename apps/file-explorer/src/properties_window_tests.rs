//! The browser's Properties dialog in the real windows: opened from the keys in both, asked for by
//! another program in File Explorer's own, and its facts selected and copied as text.
use crate::file_manager_host::Event;
use crate::shell::{self, test::TestWindow, Keysym};
use crate::{Browser, Explorer, Request, BTN_LEFT, BTN_RIGHT};
use seeddesk_app_file_browser::file_manager;
use seeddesk_app_file_browser::geom::Rect;
use seeddesk_app_file_browser::keys::Key;
use seeddesk_app_file_browser::layout;
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::worker;
use std::cell::RefCell;
use std::path::Path;
use std::sync::mpsc::Receiver;

struct Window {
    window: TestWindow<Explorer>,
    requests: Receiver<Request>,
}

impl Window {
    fn of(mut window: TestWindow<Explorer>) -> Self {
        let (commands, requests) = std::sync::mpsc::channel();
        window.with(|explorer, _| explorer.commands = commands);
        Self { window, requests }
    }

    fn own(root: &Directory) -> Self {
        Self::of(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("File Explorer", 900, 720),
            |desk, id| {
                Explorer::fixture_open(desk, id, root.path.clone(), root.path.clone()).unwrap()
            },
        ))
    }

    fn answering(root: &Directory) -> Self {
        let mut answering = crate::chooser_window::answering_for_test(&root.path);
        crate::finish_fixture_listing(&mut answering.chooser.browser);
        answering.resized(900, 720);
        Self::of(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 900, 720),
            |desk, id| Explorer::start(desk, id, Browser::Answering(Box::new(answering))).unwrap(),
        ))
    }

    /// Let the workers answer what this window asked about properties.
    fn answer(&mut self) {
        for request in self.requests.try_iter().collect::<Vec<_>>() {
            let events = RefCell::new(Vec::new());
            match request {
                Request::InspectProperties(command) => command.run(&|found| {
                    events.borrow_mut().push(worker::Event::Properties(found));
                    true
                }),
                request => events
                    .borrow_mut()
                    .extend(worker::check_answer(request).ok()),
            }
            for event in events.into_inner() {
                self.window
                    .with(|explorer, desk| explorer.worker_event(desk, event));
            }
        }
        // Controls an answer moved or enabled take no pointer for a moment.
        self.window.advance(std::time::Duration::from_secs(1));
    }

    fn event(&mut self, event: file_manager::Event) {
        self.window
            .with(|explorer, desk| explorer.file_manager_event(desk, Event::Intent(event)));
    }

    fn requested(&self) -> Option<u64> {
        let connection = self.window.app().file_manager.as_ref().unwrap();
        connection.host.properties_request()
    }

    fn title(&self) -> Option<&str> {
        let dialog = self.window.app().app.dialog.as_ref()?;
        Some(&dialog.title)
    }

    fn lines(&self) -> Vec<(Rect, String)> {
        let placed = layout::compute(&self.window.app().app);
        placed.dialog.expect("the dialog").frame.lines
    }

    fn line(&self, start: &str) -> Rect {
        self.lines()
            .into_iter()
            .find(|(_, said)| said.starts_with(start))
            .unwrap_or_else(|| panic!("no line {start}: {:?}", self.lines()))
            .0
    }
}

fn asked(lifetime: u64, path: &Path) -> file_manager::Event {
    let bytes = |path: &Path| path.as_os_str().as_encoded_bytes().to_vec();
    file_manager::Event::Files {
        version: file_manager::VERSION,
        intent: file_manager::Intent {
            correlation: lifetime,
            kind: file_manager::Kind::Properties,
            directory: bytes(path.parent().unwrap()),
            selection: vec![bytes(path)],
            startup_id: String::new(),
        },
    }
}

fn cancelled(lifetime: u64) -> file_manager::Event {
    file_manager::Event::Cancelled {
        version: file_manager::VERSION,
        correlation: lifetime,
    }
}

#[test]
fn another_programs_request_opens_the_browsers_own_dialog_for_exactly_its_lifetime() {
    let root = Directory::new("properties-asked");
    root.write("first.txt", b"first");
    root.write("second.txt", b"second");
    let mut f = Window::own(&root);
    f.event(asked(1, &root.join("first.txt")));
    f.window.turn();
    assert_eq!(f.title(), Some("Properties of first.txt"));
    assert!(
        !f.window.app().file_manager.as_ref().unwrap().report_waits(),
        "the drawn dialog was reported, once"
    );
    f.answer();
    f.line("Name: first.txt");

    // A second request waits for this one, and late words about another change nothing.
    f.event(asked(2, &root.join("second.txt")));
    f.event(cancelled(7));
    assert_eq!(f.requested(), Some(1));
    f.window.press_key(Key::Escape);
    f.window.turn();
    assert_eq!(f.requested(), Some(2));
    assert_eq!(f.title(), Some("Properties of second.txt"));
    f.event(cancelled(1));
    assert_eq!(f.title(), Some("Properties of second.txt"));
    f.event(cancelled(2));
    assert_eq!((f.title(), f.requested()), (None, None));
    assert!(f.window.is_open(f.window.window()));
}

#[test]
fn the_dialog_keeps_every_key_and_press_from_the_browser_behind_it() {
    let root = Directory::new("properties-modal");
    root.write("ordinary.txt", b"unchanged");
    let mut f = Window::own(&root);
    let row = layout::compute(&f.window.app().app).list.rows[0].0;
    f.window.click_in(row);
    f.event(asked(1, &root.join("ordinary.txt")));
    f.answer();
    let directory = f.window.app().app.directory.clone();
    f.window.chord(shell::test::CTRL, Keysym::l);
    f.window.type_text("do-not-navigate");
    f.window.chord(shell::test::CTRL, Keysym::x);
    f.window.press_key(Key::F2).press_key(Key::Delete);
    f.window.chord(shell::test::ALT, Keysym::Up);
    f.window.click(5.0, 5.0);
    let app = &f.window.app().app;
    assert_eq!(app.directory, directory);
    assert_eq!(
        app.dialog.as_ref().unwrap().title,
        "Properties of ordinary.txt"
    );
    assert!(app.filter.text().is_empty() && !app.foreground_pending());
    assert!(f.window.copied_text().is_none());
    assert_eq!(
        std::fs::read(root.join("ordinary.txt")).unwrap(),
        b"unchanged"
    );
}

#[test]
fn alt_enter_opens_properties_in_both_windows_and_its_facts_copy_as_text() {
    let root = Directory::new("properties-both");
    root.write("ordinary.txt", b"unchanged");
    for mut f in [Window::own(&root), Window::answering(&root)] {
        let row = layout::compute(&f.window.app().app).list.rows[0].0;
        f.window.advance(std::time::Duration::from_secs(1));
        f.window.click_in(row);
        f.window.chord(shell::test::ALT, Keysym::Return);
        assert_eq!(f.title(), Some("Properties of ordinary.txt"));
        f.answer();

        let kind = f.line("Kind: File");
        let (x, y) = (f64::from(kind.x), f64::from(kind.centre_y()));
        assert!(f.window.selects_text_at(x + 4.0, y, false));
        f.window
            .drag((x + 0.5, y), (f64::from(kind.right()) - 1.0, y), 8);
        f.window.chord(shell::test::CTRL, Keysym::c);
        assert_eq!(f.window.copied_text().as_deref(), Some("Kind: File"));
        assert!(f.title().is_some(), "selecting closes nothing");

        // A triple click takes one line, and the secondary button offers to copy it.
        let name = f.line("Name: ordinary.txt");
        let at = (f64::from(name.x) + 4.0, f64::from(name.centre_y()));
        for _ in 0..3 {
            f.window.click(at.0, at.1);
        }
        f.window
            .move_to(at.0, at.1)
            .press(BTN_RIGHT)
            .release(BTN_RIGHT);
        f.window.press_key(Key::Enter);
        assert_eq!(
            f.window.copied_text().as_deref(),
            Some("Name: ordinary.txt")
        );

        let close = layout::compute(&f.window.app().app)
            .dialog
            .unwrap()
            .frame
            .buttons[0];
        f.window.hover(close).press(BTN_LEFT).release(BTN_LEFT);
        assert!(f.title().is_none());
    }
}
