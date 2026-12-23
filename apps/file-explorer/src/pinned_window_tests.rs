//! Pinned folders, the line between two columns, and the document they share, through the real
//! window of File Explorer and the one that answers another program's file question.
use crate::shell::test::TestWindow;
use crate::{pinned, shell, Browser, Event, Explorer, Kept, Request};
use seeddesk_app_file_browser::pinned::{Ask, At, Change, Found, Store};
use seeddesk_app_file_browser::shell::{Application, CursorShape, DndAction, DropTaking};
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::wait::{first_ready, Forever, Interest};
use seeddesk_app_file_browser::{drag, geom::Rect, layout};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

const URI_LIST: &str = "text/uri-list";

struct Bench {
    window: TestWindow<Explorer>,
    requests: Receiver<Request>,
    _original_commands: std::sync::mpsc::Sender<Request>,
}

impl Bench {
    /// What the window asks its worker comes here instead, so each answer is
    /// waited for where it is given.
    fn of(mut window: TestWindow<Explorer>) -> Self {
        let (commands, requests) = channel();
        let original = window.with(|explorer, _| {
            explorer.file_lists.hold_for_test();
            std::mem::replace(&mut explorer.commands, commands)
        });
        Self {
            window,
            requests,
            _original_commands: original,
        }
    }

    fn own(scratch: &Directory, store: &Store) -> Self {
        let home = scratch.path.clone();
        let kept = Kept {
            pinned: Some(store.clone()),
            ..Kept::default()
        };
        Self::of(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(crate::TITLE, 900, 700),
            |desk, window| {
                let text = crate::text::Text::new().expect("the font");
                let mut app = crate::browser(text, home.clone(), home, &kept);
                crate::finish_fixture_listing(&mut app);
                Explorer::start(desk, window, Browser::Own(Box::new(app))).expect("a window")
            },
        ))
    }

    fn answering(scratch: &Directory, store: &Store) -> Self {
        let mut answering = crate::chooser_window::answering_for_test(&scratch.path);
        answering.chooser.browser.remember_pinned_in(store);
        answering.resized(900, 700);
        Self::of(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 900, 700),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                    .expect("a window")
            },
        ))
    }

    /// Answer everything asked about the pinned folders, with the workers
    /// that do.
    fn serve(&mut self) {
        loop {
            self.window.turn();
            let asks: Vec<Ask> = self
                .requests
                .try_iter()
                .filter_map(|request| match request {
                    Request::Pinned(ask) => Some(ask),
                    _ => None,
                })
                .collect();
            if asks.is_empty() {
                return;
            }
            for ask in asks {
                let expected = match &ask {
                    Ask::Read(_) | Ask::Change(..) => 1,
                    Ask::Probe(paths) => paths.len(),
                };
                let (send, answers) = channel();
                pinned::perform(ask, &(Arc::new(move |found| send.send(found).is_ok()) as _));
                for _ in 0..expected {
                    let found: Found = answers.recv().expect("an answer to every question");
                    self.window.with(|explorer, desk| {
                        explorer.worker_event(desk, Event::Pinned(found));
                    });
                }
            }
        }
    }

    /// Wait until the document was heard to change, and read it.
    fn hear(&mut self) {
        let watch = self
            .window
            .app()
            ._pinned_watch
            .clone()
            .expect("the document is followed");
        first_ready(&[(watch.as_fd(), Interest::Readable)], &Forever).expect("the watch");
        self.window.dispatch();
        self.serve();
    }

    fn names(&self) -> Vec<String> {
        self.window
            .app()
            .app
            .pins()
            .iter()
            .map(pinned::Pin::name)
            .collect()
    }

    fn layout(&self) -> layout::Layout {
        layout::compute(&self.window.app().app)
    }

    fn drop_on(&mut self, area: Rect, paths: &[PathBuf]) {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let wish = self
            .window
            .drag_over(x, y, &[URI_LIST])
            .expect("the section takes folders");
        assert_eq!(
            wish.preferred,
            DndAction::Copy,
            "their window keeps what it carried"
        );
        let taking = self.window.drop_at(
            x,
            y,
            vec![(URI_LIST.to_owned(), drag::uri_list(paths).into_bytes())],
            DndAction::Copy,
        );
        assert!(matches!(taking, DropTaking::Read(_)));
        assert_eq!(
            self.window.app().file_lists.held_for_test(),
            1,
            "whether they are folders is asked off the window's thread"
        );
        self.window.with(|explorer, desk| {
            let (id, done) = explorer.file_lists.release_for_test().expect("the list");
            explorer.file_list_done(desk, id, done);
        });
    }
}

#[test]
fn both_windows_pin_what_is_dropped_there_and_hear_of_each_other_s_pins() {
    for open in [Bench::own, Bench::answering] {
        let scratch = Directory::new("explorer-pinned-window");
        for folder in ["photos", "music"] {
            std::fs::create_dir(scratch.join(folder)).unwrap();
        }
        let store = Store::at(scratch.join("state/pinned.json"));
        let mut bench = open(&scratch, &store);
        bench.serve();
        assert!(bench.layout().sidebar.pinned_heading.is_empty());

        let list = bench.layout().list.body;
        let (x, y) = (f64::from(list.centre_x()), f64::from(list.bottom() - 4));
        assert!(bench.window.drag_over(x, y, &["text/plain"]).is_none());
        assert!(
            bench.layout().sidebar.pinned_hint.is_empty(),
            "words are no folder"
        );
        bench.window.drag_over(x, y, &[URI_LIST]);
        let hint = bench.layout().sidebar.pinned_hint;
        assert!(!hint.is_empty(), "there is somewhere to carry a folder to");
        bench.drop_on(hint, &[scratch.join("photos")]);
        bench.serve();
        assert_eq!(bench.window.drop_adopted(), Some(true));
        assert_eq!(bench.names(), ["photos"]);
        assert!(scratch.join("photos").is_dir());

        // Another window, which shares nothing with this one but the file.
        let (send, written) = channel();
        pinned::perform(
            Ask::Change(
                Store::at(store.path()),
                Change::Pin {
                    paths: vec![scratch.join("music")],
                    at: At::End,
                },
            ),
            &(Arc::new(move |found| send.send(found).is_ok()) as _),
        );
        assert!(matches!(
            written.recv(),
            Ok(Found::Pins { pins: Ok(pins), .. }) if pins.len() == 2
        ));
        bench.window.leave();
        while bench.names().len() < 2 {
            bench.hear();
        }
        assert_eq!(bench.names(), ["photos", "music"]);
        let _ = bench.window.frame();

        // Coming back to the window looks again, for a drive that came or
        // went without a word.
        bench.window.focus(false).focus(true);
        let asked: Vec<_> = bench.requests.try_iter().collect();
        assert!(asked.iter().any(
            |request| matches!(request, Request::Pinned(Ask::Probe(paths)) if paths.len() == 2)
        ));
    }
}

#[test]
fn a_tab_is_carried_along_the_strip_in_both_windows_and_still_takes_files() {
    for open in [Bench::own, Bench::answering] {
        let scratch = Directory::new("explorer-tab-window");
        for folder in ["photos", "music"] {
            std::fs::create_dir(scratch.join(folder)).unwrap();
        }
        let store = Store::at(scratch.join("state/pinned.json"));
        let mut bench = open(&scratch, &store);
        bench.window.with(|explorer, _| {
            explorer.app.open_tab(scratch.join("photos"), false);
            explorer.app.open_tab(scratch.join("music"), false);
        });
        let strip = bench.layout().tabs.expect("a strip");
        let at = |index: usize| strip.slots[index].visible.middle();
        let end = strip.slots[2].visible;
        bench
            .window
            .drag(at(0), (f64::from(end.right() - 2), at(0).1), 4);
        let app = &bench.window.app().app;
        assert_eq!(app.tab_titles()[..2], ["music", "photos"]);
        assert_eq!((app.shown_tab(), &app.directory), (2, &scratch.path));

        let strip = bench.layout().tabs.expect("a strip");
        let (x, y) = strip.slots[1].visible.middle();
        assert!(bench.window.drag_over(x, y, &[URI_LIST]).is_some());
        let target = bench.window.app().app.drop_target().expect("the tab");
        assert_eq!(target.into, scratch.join("photos"));
        bench.window.drag_away();
    }
}

#[test]
fn the_line_between_two_columns_is_dragged_in_both_windows() {
    for open in [Bench::own, Bench::answering] {
        let scratch = Directory::new("explorer-column-window");
        scratch.write("a.txt", "a");
        let store = Store::at(scratch.join("state/pinned.json"));
        let mut bench = open(&scratch, &store);
        let table = bench.layout().list.table;
        let line = table.dividers[0];
        let (x, y) = (f64::from(line.centre_x()), f64::from(line.centre_y()));
        let cursor = |bench: &Bench| {
            let window = bench.window.window();
            bench.window.app().cursor(window)
        };
        assert_ne!(cursor(&bench), CursorShape::ColumnResize);
        bench.window.move_to(x, y);
        assert_eq!(cursor(&bench), CursorShape::ColumnResize);
        bench.window.press(shell::BTN_LEFT).move_to(x - 40.0, y);
        bench.window.move_to(x - 40.0, y + 300.0);
        assert_eq!(cursor(&bench), CursorShape::ColumnResize);
        bench.window.release(shell::BTN_LEFT);
        assert_ne!(cursor(&bench), CursorShape::ColumnResize);
        let after = bench.layout().list.table;
        assert_eq!(after.spans[1].1, table.spans[1].1 + 40);
        assert_eq!(after.spans[0].1, table.spans[0].1 - 40);
    }
}
