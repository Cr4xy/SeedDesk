//! When the open folder is read, and what is drawn while it is, through File Explorer's own
//! window. The window's worker is the test, so every reading is seen and answered where it is
//! asked for.
use crate::reading::REFRESH;
use crate::shell::test::TestWindow;
use crate::{shell, trash, Browser, Event, Explorer, Request};
use seeddesk_app_file_browser::animation;
use seeddesk_app_file_browser::app::ListOwner;
use seeddesk_app_file_browser::frames::Damage;
use seeddesk_app_file_browser::settle::QUIET;
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::wait::{first_ready, Forever, Interest};
use seeddesk_app_file_browser::{files, paint};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::slice::from_ref;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

struct Bench {
    window: TestWindow<Explorer>,
    requests: Receiver<Request>,
    _original_commands: Sender<Request>,
    /// The readings asked for and not answered yet, and how often Git was
    /// asked about a folder.
    readings: Vec<(u64, PathBuf)>,
    git: Vec<PathBuf>,
}

impl Bench {
    fn open(folder: &Path) -> Self {
        let folder = folder.to_owned();
        Self::of(TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(crate::TITLE, 900, 700),
            |desk, window| {
                Explorer::fixture_open(desk, window, folder.clone(), folder).expect("a window")
            },
        ))
    }

    /// `window` opens on a folder that can be followed. It has the keyboard from the start, so one
    /// that cannot might be read again before its requests come here, and that reading would never
    /// be answered.
    fn of(mut window: TestWindow<Explorer>) -> Self {
        let (commands, requests) = channel();
        let original =
            window.with(|explorer, _| std::mem::replace(&mut explorer.commands, commands));
        let mut bench = Self {
            window,
            requests,
            _original_commands: original,
            readings: Vec::new(),
            git: Vec::new(),
        };
        bench.follow();
        let explorer = bench.window.app();
        assert!(
            explorer.follower.active(&explorer.app.directory),
            "a bench opens on a folder that can be followed"
        );
        bench.take();
        bench.readings.clear();
        bench.git.clear();
        bench
    }

    /// Wait until the open folder is followed, or known not to be.
    fn follow(&mut self) {
        while self.window.app().follower.arming() {
            self.hear();
        }
        self.window.turn();
    }

    /// Wait for the next thing the watch has to say, and let the window hear
    /// it.
    fn hear(&mut self) {
        let watcher = self.window.app().follower.watcher().expect("a watch");
        first_ready(&[(watcher.as_fd(), Interest::Readable)], &Forever).expect("the watch");
        self.window.dispatch();
    }

    /// Wait until the window knows of a change it has not read yet. The watch
    /// may first have to say that it began.
    fn hear_change(&mut self) {
        while self.window.app().reading.wait(self.window.now()).is_none() {
            self.hear();
        }
    }

    /// Sort what the window asked for, letting it open every folder it asks
    /// about.
    fn take(&mut self) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                Request::InspectNavigation { request, path } => {
                    self.window.with(|explorer, desk| {
                        explorer.worker_event(
                            desk,
                            Event::NavigationInspected {
                                request,
                                path,
                                directory: Ok(true),
                            },
                        );
                    });
                    self.window.turn();
                }
                Request::ListDirectory {
                    owner: ListOwner::Main,
                    request,
                    path,
                } => self.readings.push((request, path)),
                Request::TrashList { request } => {
                    self.readings.push((request, PathBuf::from(trash::VIEW)));
                }
                Request::Git {
                    path: Some(path), ..
                } => self.git.push(path),
                _ => {}
            }
        }
    }

    fn go(&mut self, folder: &Path) {
        self.window.with(|explorer, _| explorer.app.go(folder));
        self.window.turn();
        self.take();
    }

    fn read_folders(&mut self) -> Vec<PathBuf> {
        self.take();
        self.readings.iter().map(|(_, path)| path.clone()).collect()
    }

    /// Answer every reading with what is in the folder now.
    fn answer(&mut self) {
        self.take();
        for (request, path) in std::mem::take(&mut self.readings) {
            let entries = files::list(&path);
            self.window.with(|explorer, desk| {
                explorer.worker_event(
                    desk,
                    Event::DirectoryListed {
                        request,
                        path,
                        entries: entries.map(files::Listing::from),
                    },
                );
            });
            self.window.turn();
        }
    }
}

#[test]
fn opening_a_folder_follows_it_and_then_reads_it_once() {
    let scratch = Directory::new("reading-once");
    let (first, next) = (scratch.join("first"), scratch.join("next"));
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&next).unwrap();
    let mut bench = Bench::open(&first);
    bench.go(&next);
    bench.follow();
    assert_eq!(bench.read_folders(), from_ref(&next));
    assert_eq!(bench.git, from_ref(&next), "and Git is asked once");
    bench.answer();

    // What is written once it is followed is heard, and read when it rests.
    bench.git.clear();
    // Making a folder is one change; a file written would be several.
    std::fs::create_dir(next.join("made-elsewhere")).unwrap();
    bench.hear_change();
    assert_eq!(bench.read_folders(), [] as [PathBuf; 0], "not at once");
    bench.window.advance(QUIET);
    assert_eq!(bench.read_folders(), from_ref(&next));
    assert_eq!(bench.git, [next]);
    bench.answer();
    assert_eq!(bench.window.app().app.row_count(), 1);
}

#[test]
fn a_folder_nothing_follows_is_read_again_calmly_and_drawn_only_for_a_change() {
    let scratch = Directory::new("reading-unfollowed");
    let real = scratch.join("real");
    std::fs::create_dir(&real).unwrap();
    seeddesk_atomic_file::write(real.join("one.txt"), "1").unwrap();
    // A folder reached through a link is left to the disk worker.
    let link = scratch.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut bench = Bench::open(&scratch.path);
    bench.window.focus(true);
    bench.go(&link);
    bench.follow();
    assert!(bench.window.app().unfollowed() || bench.window.app().app.reading_directory());
    assert_eq!(bench.read_folders(), from_ref(&link));
    bench.answer();

    bench.window.advance(REFRESH / 2);
    assert_eq!(bench.read_folders(), [] as [PathBuf; 0]);
    let painted = bench.window.painted();
    bench.window.advance(REFRESH);
    assert_eq!(
        bench.read_folders(),
        from_ref(&link),
        "one reading, not many"
    );
    bench.answer();
    assert_eq!(
        bench.window.painted(),
        painted,
        "a folder that is as it was draws nothing"
    );
    bench.follow();
    seeddesk_atomic_file::write(real.join("two.txt"), "2").unwrap();
    bench.window.advance(REFRESH);
    bench.answer();
    assert!(bench.window.painted() > painted, "a new file is drawn");
    assert_eq!(bench.window.app().app.row_count(), 2);

    // Away from the keyboard it is left alone, however long, and coming back
    // looks at once.
    bench.follow();
    bench.window.focus(false);
    bench.window.advance(REFRESH * 10);
    assert_eq!(bench.read_folders(), [] as [PathBuf; 0]);
    bench.window.focus(true);
    assert_eq!(bench.read_folders(), [link]);
}

#[test]
fn the_trash_is_followed_rather_than_read_over_and_over() {
    let scratch = Directory::new("reading-trash");
    let mut bench = Bench::open(&scratch.path);
    bench.window.focus(true);
    bench.go(Path::new(trash::VIEW));
    bench.follow();
    let explorer = bench.window.app();
    assert!(explorer.app.in_trash());
    assert_eq!(explorer.follower.places(), trash::home_folders());
    assert!(explorer.follower.active(Path::new(trash::VIEW)));
    assert_eq!(bench.read_folders(), [PathBuf::from(trash::VIEW)]);
    let (request, _) = bench.readings.pop().unwrap();
    bench.window.with(|explorer, desk| {
        explorer.worker_event(
            desk,
            Event::TrashListed {
                request,
                listing: trash::Listing::default(),
            },
        );
    });
    bench.window.turn();
    bench.window.advance(REFRESH * 3);
    assert_eq!(bench.read_folders(), [] as [PathBuf; 0]);
    bench.window.focus(false).focus(true);
    assert_eq!(
        bench.read_folders(),
        [PathBuf::from(trash::VIEW)],
        "another volume's Trash may have changed meanwhile"
    );
}

#[test]
fn reading_a_folder_wakes_no_window_and_draws_no_frames() {
    let scratch = Directory::new("reading-quietly");
    scratch.write("notes.txt", "1");
    let mut bench = Bench::open(&scratch.path);
    bench.window.with(|explorer, _| explorer.app.reload());
    bench.window.turn();
    let painted = bench.window.painted();
    bench.window.advance(Duration::from_secs(5));
    assert!(bench.window.app().app.reading_directory());
    assert!(!bench.window.app().app.spinning(), "no mark turns for it");
    assert_eq!(bench.window.painted(), painted);
}

#[test]
fn a_waiting_mark_turns_with_the_display_and_draws_only_itself() {
    let scratch = Directory::new("reading-spinner");
    let mut bench = Bench::open(&scratch.path);
    let window = &mut bench.window;
    window.screen_reader();
    window.with(|explorer, _| {
        explorer.app.busy = Some("Working…".into());
        explorer.dirty = true;
    });
    window.turn();
    for millihertz in [60_000, 165_000] {
        window.set_refresh(Some(millihertz));
        window.turn();
        window.advance(animation::frame());
        let marks = paint::spinners(&window.app().app);
        assert_eq!(marks.len(), 1);
        let (painted, described) = (window.painted(), window.described());
        let before = window.frame();
        window.advance(animation::frame() * 10);
        assert_eq!(
            window.painted(),
            painted + 10,
            "one frame for each refresh at {millihertz} mHz"
        );
        assert_eq!(window.repainted(), Damage::Area(marks[0]));
        assert_eq!(window.described(), described, "nothing is read out again");
        let after = window.frame();
        let turned = (marks[0].y..marks[0].bottom())
            .flat_map(|y| (marks[0].x..marks[0].right()).map(move |x| (x, y)))
            .any(|(x, y)| before.at(x, y) != after.at(x, y));
        assert!(turned, "the mark turned");
    }
    window.with(|explorer, _| {
        explorer.app.busy = None;
        explorer.dirty = true;
    });
    window.turn();
    let painted = window.painted();
    window.advance(Duration::from_secs(5));
    assert_eq!(window.painted(), painted, "and stops with the work");
}

#[test]
fn the_tray_icon_is_made_again_only_when_it_says_something_else() {
    let scratch = Directory::new("reading-tray");
    let mut bench = Bench::open(&scratch.path);
    let window = &mut bench.window;
    let work = |window: &mut TestWindow<Explorer>, percent: Option<u8>| {
        window.with(|explorer, _| {
            explorer.app.busy = Some("Copying…".into());
            explorer.app.busy_progress = percent;
        });
        for _ in 0..20 {
            window.turn();
        }
        window.app().tray_made
    };
    let made = work(window, Some(1));
    assert_eq!(work(window, Some(1)), made, "nothing about it changed");
    assert!(work(window, Some(2)) > made);
    window.with(|explorer, _| explorer.app.busy = None);
    window.turn();
    assert!(window.app().tray_shows.is_none());
}

#[test]
fn a_question_showing_an_apps_own_place_leaves_the_disk_alone() {
    use seeddesk_app_file_browser::chooser::Place;
    let scratch = Directory::new("reading-place");
    let real = scratch.join("real");
    std::fs::create_dir(&real).unwrap();
    let link = scratch.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut answering = crate::chooser_window::answering_for_test(&scratch.path);
    crate::finish_fixture_listing(&mut answering.chooser.browser);
    answering.chooser.offer_place(Place {
        label: "Recent files".into(),
        when_empty: "Nothing yet".into(),
        items: Vec::new(),
    });
    answering.resized(900, 700);
    let mut bench = Bench::of(TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new("Open", 900, 700),
        |desk, window| {
            Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                .expect("a window")
        },
    ));
    bench.go(&link);
    bench.follow();
    bench.answer();
    let place = |bench: &mut Bench, show: bool| {
        bench.window.with(|explorer, _| {
            let chooser = &mut explorer.app.answering_mut().unwrap().chooser;
            if show {
                chooser.show_place(0);
            } else {
                chooser.show_disk();
            }
        });
        bench.window.turn();
        bench.answer();
    };
    assert!(bench.window.app().unfollowed());
    place(&mut bench, true);
    bench.window.advance(REFRESH * 3);
    assert_eq!(bench.read_folders(), [] as [PathBuf; 0]);
    place(&mut bench, false);
    bench.follow();
    bench.window.advance(REFRESH);
    assert_eq!(bench.read_folders(), from_ref(&link));
}
