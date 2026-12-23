use super::*;
use crate::git::{Head, Mark, Marked, Operation, Reading, Status, Upstream};
use crate::test_helpers::{render_pixels, Directory};
use std::collections::BTreeMap;
use std::ffi::OsString;

#[track_caller]
fn window(files: &[&str]) -> (Directory, App) {
    let home = Directory::new("git-flow");
    for name in files {
        home.write(name, b"text");
    }
    let mut app = App::fixture(
        crate::text::Text::new().unwrap(),
        home.path.clone(),
        home.path.clone(),
    );
    app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
    (home, app)
}

#[track_caller]
fn asked(app: &mut App) -> (u64, Option<PathBuf>) {
    match app.take_git_question() {
        Some(Request::Git { request, path }) => (request, path),
        other => panic!("the window asks Git: {other:?}"),
    }
}

fn reading(app: &App, marks: &[(&str, Mark, bool)], status: Option<Status>) -> Reading {
    let status = status.map(|mut status| {
        status.marks = marks
            .iter()
            .map(|(name, mark, inside)| {
                (
                    OsString::from(name),
                    Marked {
                        mark: *mark,
                        inside: *inside,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        status
    });
    Reading {
        work_tree: app.directory.clone(),
        head: Head::Branch("main".into()),
        operation: None,
        status,
        unread: false,
        unknown_extension: None,
    }
}

fn answer(app: &mut App, request: u64, reading: Option<Reading>) -> bool {
    let path = app.directory.clone();
    app.worker_event(crate::worker::Event::Git {
        request,
        path,
        reading: reading.map(Box::new),
    })
}

#[test]
fn a_repository_using_an_unhandled_extension_shows_only_the_reason() {
    let (_home, mut app) = window(&["plain.txt"]);
    let (request, _) = asked(&mut app);
    let said = Reading {
        head: Head::Unknown,
        unknown_extension: Some("extensions.somefutureformat".into()),
        ..reading(&app, &[], None)
    };
    assert!(answer(&mut app, request, Some(said)));
    assert_eq!(
        app.git_summary().as_deref(),
        Some(
            "Git information not shown: this repository uses extensions.somefutureformat, \
             which File Explorer does not read"
        )
    );
    assert_eq!(app.git_mark(app.entry_named("plain.txt")), None);
}

#[test]
fn rows_wear_what_git_said_and_the_status_line_names_the_branch() {
    let (_home, mut app) = window(&["edited.txt", "plain.txt"]);
    let (request, path) = asked(&mut app);
    assert_eq!(path.as_deref(), Some(app.directory.as_path()));
    let status = Status {
        changed: 1,
        new: 2,
        upstream: Some(Upstream {
            name: "origin/main".into(),
            ahead: 2,
            behind: 0,
        }),
        ..Status::default()
    };
    let said = reading(&app, &[("edited.txt", Mark::Changed, false)], Some(status));
    assert!(answer(&mut app, request, Some(said)));
    assert_eq!(
        app.git_mark(app.entry_named("edited.txt"))
            .map(|marked| marked.mark),
        Some(Mark::Changed)
    );
    assert_eq!(app.git_mark(app.entry_named("plain.txt")), None);
    let summary = app.summary();
    for part in [
        ui::format("git.branch", &[("branch", "main")]),
        ui::plural("git.ahead", 2, &[("count", &crate::regional::integer(2))]),
        ui::plural("git.changed", 1, &[("count", &crate::regional::integer(1))]),
        ui::plural("git.new", 2, &[("count", &crate::regional::integer(2))]),
    ] {
        assert!(summary.contains(&part), "{part:?} in {summary:?}");
    }
    assert!(
        !summary.contains(&ui::plural(
            "git.behind",
            0,
            &[("count", &crate::regional::integer(0))]
        )),
        "nothing to pull is not said"
    );
}

#[test]
fn an_answer_to_an_older_question_or_about_another_folder_changes_nothing() {
    let (home, mut app) = window(&["edited.txt"]);
    std::fs::create_dir(home.join("below")).unwrap();
    let (old, _) = asked(&mut app);
    let said = reading(
        &app,
        &[("edited.txt", Mark::Changed, false)],
        Some(Status::default()),
    );
    app.enter(&home.join("below"));
    app.enter(&home.path);
    let (newer, _) = asked(&mut app);
    assert_ne!(old, newer);
    assert!(!answer(&mut app, old, Some(said.clone())));
    assert!(app.git().is_none());
    assert!(!app.worker_event(crate::worker::Event::Git {
        request: newer,
        path: home.join("below"),
        reading: Some(Box::new(said.clone())),
    }));
    assert!(answer(&mut app, newer, Some(said)));
}

#[test]
fn asking_again_keeps_the_marks_until_git_answers_and_a_folder_outside_drops_them() {
    let (_home, mut app) = window(&["edited.txt"]);
    let (request, _) = asked(&mut app);
    let full = reading(
        &app,
        &[("edited.txt", Mark::Changed, false)],
        Some(Status {
            changed: 1,
            ..Status::default()
        }),
    );
    assert!(answer(&mut app, request, Some(full)));
    app.refresh_git();
    let (again, _) = asked(&mut app);
    assert_eq!(again, request, "an answer on its way still counts");
    let quick = reading(&app, &[], None);
    answer(&mut app, again, Some(quick));
    assert_eq!(
        app.git_mark(app.entry_named("edited.txt"))
            .map(|marked| marked.mark),
        Some(Mark::Changed),
        "no badge blinks out while Git is asked again"
    );
    assert!(answer(&mut app, again, None));
    assert!(app.git().is_none());
    assert_eq!(app.git_mark(app.entry_named("edited.txt")), None);
    assert!(!app
        .summary()
        .contains(&ui::format("git.branch", &[("branch", "main")])));
}

#[test]
fn everything_in_a_folder_git_does_not_track_is_new_rather_than_unchanged() {
    let (_home, mut app) = window(&["fresh.txt"]);
    let (request, _) = asked(&mut app);
    let said = reading(
        &app,
        &[],
        Some(Status {
            whole: Some(Mark::New),
            ..Status::default()
        }),
    );
    assert!(answer(&mut app, request, Some(said)));
    assert_eq!(
        app.git_mark(app.entry_named("fresh.txt"))
            .map(|marked| marked.mark),
        Some(Mark::New)
    );
    let summary = app.git_summary().unwrap();
    assert!(summary.contains(ui::text("git.mark.new")), "{summary:?}");
    assert!(!summary.contains(ui::text("git.clean")), "{summary:?}");
}

#[test]
fn an_unfinished_rebase_and_a_folders_contents_are_said_in_words() {
    let (_home, mut app) = window(&["src.txt"]);
    let (request, _) = asked(&mut app);
    let mut said = reading(
        &app,
        &[("src.txt", Mark::Conflicted, true)],
        Some(Status {
            conflicted: 1,
            ..Status::default()
        }),
    );
    said.operation = Some(Operation::Rebasing { step: Some((3, 7)) });
    assert!(answer(&mut app, request, Some(said)));
    let summary = app.summary();
    let step = ui::format(
        "git.rebasing.step",
        &[
            ("step", &crate::regional::integer(3)),
            ("steps", &crate::regional::integer(7)),
        ],
    );
    assert!(summary.contains(&step), "{summary:?}");
    let index = (0..app.row_count())
        .find(|index| app.row(*index).is_some_and(|entry| entry.name == "src.txt"))
        .unwrap();
    app.land_on(index);
    assert!(
        app.summary()
            .contains(ui::text("git.mark.inside.conflicted")),
        "the chosen row says what Git says of it"
    );
}

#[track_caller]
fn painted<const N: usize>(app: &App, colours: [u32; N], keep: bool) -> [usize; N] {
    let pixels = render_pixels(app, keep);
    colours.map(|colour| {
        pixels
            .iter()
            .filter(|pixel| (**pixel & 0x00ff_ffff) == (colour & 0x00ff_ffff))
            .count()
    })
}

#[test]
fn every_state_wears_its_own_badge_in_every_view() {
    let (_home, mut app) = window(&[
        "edited.txt",
        "staged.txt",
        "fresh.txt",
        "fought.txt",
        "built.log",
        "plain.txt",
    ]);
    let (request, _) = asked(&mut app);
    let colours = [
        crate::theme::role_locked(),
        crate::theme::role_link(),
        crate::theme::role_text_success(),
        crate::theme::role_text_error(),
    ];
    let views = [View::List, View::Preview, View::Grid];
    let plain = views.map(|view| {
        app.set_view(view);
        painted(&app, colours, false)
    });
    let said = reading(
        &app,
        &[
            ("edited.txt", Mark::Changed, false),
            ("staged.txt", Mark::Staged, false),
            ("fresh.txt", Mark::New, false),
            ("fought.txt", Mark::Conflicted, false),
            ("built.log", Mark::Ignored, false),
        ],
        Some(Status {
            changed: 1,
            staged: 1,
            new: 1,
            conflicted: 1,
            ..Status::default()
        }),
    );
    assert!(answer(&mut app, request, Some(said)));
    for (view, plain) in views.into_iter().zip(plain) {
        app.set_view(view);
        let badged = painted(&app, colours, true);
        for (index, (badged, plain)) in badged.into_iter().zip(plain).enumerate() {
            assert!(badged > plain, "colour {index} in {view:?}");
        }
    }
}

#[test]
fn trash_is_never_asked_about() {
    let (_home, mut app) = window(&[]);
    asked(&mut app);
    app.go(Path::new(crate::trash::VIEW));
    let (_, path) = asked(&mut app);
    assert_eq!(path, None);
}

/// A folder of pictures of every shape, each changed in Git.
#[track_caller]
fn changed_pictures(view: View) -> (Directory, App) {
    let home = Directory::new("git-pictures");
    let shapes = [
        ("a-wide.png", 480, 120),
        ("b-tall.png", 120, 480),
        ("c-square.png", 300, 300),
        ("d-icon.png", 16, 16),
        ("e-camera.png", 600, 400),
    ];
    for (name, width, height) in shapes {
        let blue = [20, 40, 230, 255].repeat((width * height) as usize);
        home.write(name, crate::png::encode(width, height, &blue).unwrap());
    }
    home.write("f-notes.txt", b"some words\nand more of them");
    let mut app = App::fixture(
        crate::text::Text::new().unwrap(),
        home.path.clone(),
        home.path.clone(),
    );
    app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
    app.set_view(view);
    app.clear_selection();
    app.work_now();
    let (request, _) = asked(&mut app);
    let marks: Vec<(&str, Mark, bool)> = shapes
        .iter()
        .map(|(name, ..)| (*name, Mark::Changed, false))
        .chain([("f-notes.txt", Mark::New, false)])
        .collect();
    let read = reading(&app, &marks, Some(Status::default()));
    assert!(answer(&mut app, request, Some(read)));
    (home, app)
}

#[test]
fn a_badge_hangs_on_the_picture_and_nothing_fills_the_room_beside_it() {
    for view in [View::Grid, View::Preview, View::List] {
        let (_home, app) = changed_pictures(view);
        let pixels = render_pixels(&app, true);
        let width = crate::theme::INITIAL_WIDTH;
        let pixel = |x: i32, y: i32| pixels[(y * width + x) as usize] & 0x00ff_ffff;
        let blue = |pixel: u32| pixel & 0xff > 0xc0 && (pixel >> 16) & 0xff < 0x40;
        let layout = layout::compute(&app);
        for (cell, index) in &layout.list.rows {
            let entry = app.row(*index).expect("a row");
            let Some(Preview::Picture(picture)) = app.preview_of(entry) else {
                continue;
            };
            let area = if view == View::List {
                layout.list.mark(*cell)
            } else {
                layout.list.art(*cell)
            };
            let drawn = layout::look_picture(area, picture);
            assert_eq!(
                drawn.width >= drawn.height,
                picture.width() >= picture.height(),
                "{} keeps its shape",
                entry.name
            );
            let name = &entry.name;
            assert!(
                blue(pixel(drawn.x, drawn.y)),
                "{name} in {view:?} starts in its own corner"
            );
            if view == View::List {
                continue;
            }
            assert!(
                !blue(pixel(drawn.right() - 8, drawn.bottom() - 8)),
                "the badge of {name} in {view:?} lies on the picture's corner"
            );
            for (x, y) in [
                (area.x, area.bottom() - 1),
                (area.right() - 1, area.bottom() - 1),
            ] {
                if !drawn.holds(f64::from(x), f64::from(y)) {
                    assert_eq!(
                        pixel(x, y),
                        pixel(area.x - 1, area.y + 2),
                        "nothing is drawn in the room beside {name} in {view:?}"
                    );
                }
            }
        }
    }
}
