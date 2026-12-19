//! The sidebar's places while the background is still finding them: a new
//! window reads nothing about them, answers arrive in any order, and none of
//! them moves a row under a held press.

use super::*;
use crate::places::{Discovered, Finding, COMPUTER, HOME, TRASH};
use crate::regional;
use crate::test_helpers::{german_preferences, raw_app, rect_centre, Directory};
use crate::worker::Event;

const DOCUMENTS: usize = 2;
const DOWNLOADS: usize = 3;
const PICTURES: usize = 4;

/// A window on a scratch home whose first listing has been read. The
/// discovery it asked for is taken from it rather than carried out, so every
/// answer it gets is one the test hands it.
#[track_caller]
fn window(name: &str) -> (Directory, App, u64) {
    let home = Directory::new(name);
    home.write("notes.txt", "hello");
    std::fs::create_dir(home.join("Documents")).unwrap();
    let mut app = raw_app(&home.path, &home.path);
    let asked = discovery_requests(&mut app);
    assert_eq!(asked.len(), 1, "a new window asks for its places once");
    assert_eq!(asked[0].0, home.path);
    app.finish_fixture_listing();
    let generation = asked[0].1;
    (home, app, generation)
}

fn discovery_requests(app: &mut App) -> Vec<(PathBuf, u64)> {
    app.take_requests_matching(|request| match request {
        Request::DiscoverPlaces { home, generation } => Some((home, generation)),
        _ => None,
    })
}

fn tell(app: &mut App, home: &Path, generation: u64, finding: Finding) -> bool {
    app.worker_event(Event::PlacesDiscovered(Discovered {
        scope: home.to_path_buf(),
        generation,
        finding,
    }))
}

fn settings(named: &[(usize, &Path)]) -> Finding {
    Finding::Settings(Ok(named
        .iter()
        .map(|(role, path)| (*role, path.to_path_buf()))
        .collect()))
}

fn probed(role: usize, path: &Path, present: bool) -> Finding {
    Finding::Probed {
        role,
        path: path.to_path_buf(),
        present: Ok(present),
    }
}

fn shown(app: &App) -> Vec<(usize, String)> {
    app.folder_tree
        .rows()
        .iter()
        .filter(|row| row.depth == 0)
        .map(|row| (row.node.id.0, row.node.label.clone()))
        .collect()
}

fn roles(app: &App) -> Vec<usize> {
    shown(app).into_iter().map(|(role, _)| role).collect()
}

#[test]
fn a_new_window_reads_nothing_about_its_places_and_is_usable_at_once() {
    let (home, mut app, _) = window("places-withheld");
    // Documents is really there, but nothing has looked yet, and nothing
    // stands in for the answer.
    assert_eq!(
        shown(&app),
        vec![
            (HOME, "Home".to_owned()),
            (COMPUTER, "Computer".to_owned()),
            (TRASH, "Trash".to_owned()),
        ]
    );
    assert!(app.places_checking());
    let layout = layout::compute(&app);
    assert!(!layout.sidebar.places_checking.is_empty());
    assert!(layout.sidebar.places_line.is_empty());
    let listed = app.row_names();
    assert!(listed.contains(&"notes.txt".to_owned()), "{listed:?}");
    for (index, role) in [HOME, COMPUTER, TRASH].into_iter().enumerate() {
        let (x, y) = rect_centre(layout.sidebar.places[index]);
        assert_eq!(layout.target_at(x, y), Some(Target::Place(role)));
    }
    std::fs::create_dir(home.join("Elsewhere")).unwrap();
    app.go(&home.join("Elsewhere"));
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    app.activate(Target::Place(HOME), false);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert_eq!(app.directory, home.path);
    assert_eq!(app.folder_tree.selected(), Some(&(HOME, home.path.clone())));
}

#[test]
fn answers_in_any_order_keep_the_order_and_presses_follow_roles() {
    let (home, mut app, generation) = window("places-reversed");
    let documents = home.join("Documents");
    let pictures = home.join("Pictures");
    assert!(tell(
        &mut app,
        &home.path,
        generation,
        settings(&[(DOCUMENTS, &documents), (PICTURES, &pictures)])
    ));
    assert!(tell(
        &mut app,
        &home.path,
        generation,
        probed(PICTURES, &pictures, true)
    ));
    assert_eq!(roles(&app), [HOME, PICTURES, COMPUTER, TRASH]);
    assert!(tell(
        &mut app,
        &home.path,
        generation,
        probed(DOCUMENTS, &documents, true)
    ));
    assert_eq!(
        shown(&app),
        vec![
            (HOME, "Home".to_owned()),
            (DOCUMENTS, "Documents".to_owned()),
            (PICTURES, "Pictures".to_owned()),
            (COMPUTER, "Computer".to_owned()),
            (TRASH, "Trash".to_owned()),
        ]
    );
    assert!(!app.places_checking());
    let layout = layout::compute(&app);
    assert!(layout.sidebar.places_checking.is_empty());
    let (x, y) = rect_centre(layout.sidebar.places[1]);
    assert_eq!(layout.target_at(x, y), Some(Target::Place(DOCUMENTS)));
    app.activate(Target::Place(DOCUMENTS), false);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert_eq!(app.directory, documents);
    assert_eq!(
        app.folder_tree.selected(),
        Some(&(DOCUMENTS, documents.clone()))
    );
    // Pictures going away moves Documents nowhere and keeps it chosen.
    assert!(tell(
        &mut app,
        &home.path,
        generation,
        probed(PICTURES, &pictures, false)
    ));
    assert_eq!(roles(&app), [HOME, DOCUMENTS, COMPUTER, TRASH]);
    assert_eq!(
        app.folder_tree.selected(),
        Some(&(DOCUMENTS, documents.clone()))
    );
    assert!(!tell(
        &mut app,
        Path::new("/elsewhere"),
        generation,
        probed(PICTURES, &pictures, true)
    ));
    assert_eq!(roles(&app), [HOME, DOCUMENTS, COMPUTER, TRASH]);
}

#[test]
fn two_roles_on_one_path_are_two_rows_with_their_own_presses() {
    let (home, mut app, generation) = window("places-shared-path");
    let shared = home.join("Ablage");
    std::fs::create_dir(&shared).unwrap();
    tell(
        &mut app,
        &home.path,
        generation,
        settings(&[(DOCUMENTS, &shared), (DOWNLOADS, &shared)]),
    );
    tell(
        &mut app,
        &home.path,
        generation,
        probed(DOWNLOADS, &shared, true),
    );
    tell(
        &mut app,
        &home.path,
        generation,
        probed(DOCUMENTS, &shared, true),
    );
    assert_eq!(
        shown(&app),
        vec![
            (HOME, "Home".to_owned()),
            (DOCUMENTS, "Ablage".to_owned()),
            (DOWNLOADS, "Ablage".to_owned()),
            (COMPUTER, "Computer".to_owned()),
            (TRASH, "Trash".to_owned()),
        ]
    );
    let layout = layout::compute(&app);
    assert_ne!(layout.sidebar.places[1], layout.sidebar.places[2]);
    for (index, role) in [(1, DOCUMENTS), (2, DOWNLOADS)] {
        let (x, y) = rect_centre(layout.sidebar.places[index]);
        assert_eq!(layout.target_at(x, y), Some(Target::Place(role)));
    }
    app.activate(Target::Place(DOWNLOADS), false);
    app.finish_fixture_checks();
    app.finish_fixture_listing();
    assert_eq!(app.directory, shared);
}

#[test]
fn a_language_switch_rewords_generated_places_and_keeps_found_names() {
    let (home, mut app, generation) = window("places-language");
    let dokumente = home.join("Dokumente");
    tell(
        &mut app,
        &home.path,
        generation,
        settings(&[(DOCUMENTS, &dokumente)]),
    );
    tell(
        &mut app,
        &home.path,
        generation,
        probed(DOCUMENTS, &dokumente, true),
    );
    regional::with_preferences(&german_preferences(), || {
        app.appearance_changed();
        assert_eq!(
            shown(&app),
            vec![
                (HOME, "Persönlicher Ordner".to_owned()),
                (DOCUMENTS, "Dokumente".to_owned()),
                (COMPUTER, "Computer".to_owned()),
                (TRASH, "Papierkorb".to_owned()),
            ]
        );
        assert_eq!(app.places[0].name, "Persönlicher Ordner");
        assert_eq!(app.places[3].name, "Papierkorb");
    });
    app.appearance_changed();
    assert_eq!(app.places[0].name, "Home");
    assert_eq!(app.places[1].name, "Dokumente");
    assert_eq!(roles(&app), [HOME, DOCUMENTS, COMPUTER, TRASH]);
}

#[test]
fn a_held_press_over_the_sidebar_waits_for_new_places() {
    let (home, mut app, generation) = window("places-held-press");
    let documents = home.join("Documents");
    let home_row = layout::compute(&app).sidebar.places[0];
    let (x, y) = rect_centre(home_row);
    app.pointer_moved(x, y);
    app.press();
    assert_eq!(app.press.armed(), Some(&Target::Place(HOME)));
    tell(
        &mut app,
        &home.path,
        generation,
        settings(&[(DOCUMENTS, &documents)]),
    );
    tell(
        &mut app,
        &home.path,
        generation,
        probed(DOCUMENTS, &documents, true),
    );
    assert_eq!(roles(&app), [HOME, COMPUTER, TRASH]);
    let layout = layout::compute(&app);
    assert_eq!(layout.sidebar.places[0], home_row);
    assert_eq!(layout.target_at(x, y), Some(Target::Place(HOME)));
    assert_eq!(app.press.armed(), Some(&Target::Place(HOME)));
    app.release(0);
    assert_eq!(app.directory, home.path);
    assert_eq!(
        roles(&app),
        [HOME, COMPUTER, TRASH],
        "the pointer still rests on the sidebar"
    );
    app.pointer_left();
    assert_eq!(roles(&app), [HOME, DOCUMENTS, COMPUTER, TRASH]);
}

#[test]
fn unreadable_settings_show_the_reason_and_retry_without_usual_names() {
    let (home, mut app, first) = window("places-unreadable");
    let documents = home.join("Documents");
    assert!(tell(
        &mut app,
        &home.path,
        first,
        Finding::Settings(Err("Permission denied".into()))
    ));
    assert_eq!(
        roles(&app),
        [HOME, COMPUTER, TRASH],
        "no usual names are guessed at"
    );
    let trouble = app.places_trouble().expect("the failure is shown");
    assert_eq!(trouble.message(), "Could not read where your folders are");
    assert_eq!(trouble.detail(), "Permission denied");
    let layout = layout::compute(&app);
    assert!(!layout.sidebar.places_line.is_empty());
    assert!(layout.sidebar.network_heading.y >= layout.sidebar.places_line.bottom());
    let (x, y) = rect_centre(layout.sidebar.places_retry);
    assert_eq!(layout.target_at(x, y), Some(Target::PlacesRetry));
    app.activate(Target::PlacesRetry, false);
    let asked = discovery_requests(&mut app);
    assert_eq!(asked.len(), 1);
    let second = asked[0].1;
    assert_ne!(second, first);
    assert!(app.places_trouble().is_none());
    assert!(app.places_checking());
    assert!(layout::compute(&app).sidebar.places_line.is_empty());
    // What the first attempt finds now belongs to nobody.
    assert!(!tell(
        &mut app,
        &home.path,
        first,
        settings(&[(DOCUMENTS, &documents)])
    ));
    assert!(!tell(
        &mut app,
        &home.path,
        first,
        probed(DOCUMENTS, &documents, true)
    ));
    assert_eq!(roles(&app), [HOME, COMPUTER, TRASH]);
    assert!(tell(
        &mut app,
        &home.path,
        second,
        settings(&[(DOCUMENTS, &documents)])
    ));
    assert!(tell(
        &mut app,
        &home.path,
        second,
        probed(DOCUMENTS, &documents, true)
    ));
    assert_eq!(roles(&app), [HOME, DOCUMENTS, COMPUTER, TRASH]);
    app.activate(Target::PlacesRetry, false);
    assert!(discovery_requests(&mut app).is_empty());
}

#[test]
fn a_directory_that_cannot_be_checked_is_named_with_retry() {
    let (home, mut app, generation) = window("places-unchecked");
    let documents = home.join("Documents");
    tell(
        &mut app,
        &home.path,
        generation,
        settings(&[(DOCUMENTS, &documents)]),
    );
    tell(
        &mut app,
        &home.path,
        generation,
        Finding::Probed {
            role: DOCUMENTS,
            path: documents.clone(),
            present: Err("Transport endpoint is not connected".into()),
        },
    );
    assert_eq!(roles(&app), [HOME, COMPUTER, TRASH]);
    assert_eq!(
        app.places_trouble().map(|trouble| trouble.message()),
        Some("Could not check Documents".to_owned())
    );
    assert!(!layout::compute(&app).sidebar.places_retry.is_empty());
}

#[test]
fn a_discovery_the_worker_could_not_take_is_an_error_with_retry() {
    let (home, mut app, generation) = window("places-undelivered");
    app.worker_event(Event::RequestUndelivered(Box::new(
        Request::DiscoverPlaces {
            home: home.path.clone(),
            generation,
        },
    )));
    assert!(matches!(
        app.places_trouble(),
        Some(crate::places::Trouble::Settings(_))
    ));
    assert!(!layout::compute(&app).sidebar.places_retry.is_empty());
}
