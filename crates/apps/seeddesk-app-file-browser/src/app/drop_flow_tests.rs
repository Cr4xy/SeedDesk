use super::*;
use crate::app::{DropAction, DropTarget, Outcome, Request};
use crate::layout::Target;
use crate::test_helpers::{dir_app, outcome, Directory};
use crate::worker::{Event, WorkerSource};

impl App {
    /// Take a drop the way the window does: the landing's preparation
    /// prepares the dropped paths, and the browser adopts what it prepared.
    /// The returned owner is not a success receipt.
    pub(crate) fn adopt_drop(&mut self, paths: Vec<PathBuf>) -> Option<u64> {
        let prepared = self.drop_preparation()?.prepare(paths).ok()?;
        self.adopt_prepared_drop(prepared).ok()
    }
}

struct Fixture {
    app: App,
    root: Directory,
}
impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let (root, app) = dir_app("drop-receipts");
        Self { app, root }
    }
    fn target(&self, name: &str) -> DropTarget {
        DropTarget {
            into: self.root.join(name),
            name: name.into(),
            mark: None,
        }
    }
    #[track_caller]
    fn adopt(&mut self) -> u64 {
        self.app.dropping = Some((self.target("destination"), self.app.drop_action));
        self.app.adopt_drop(vec![self.root.join("source")]).unwrap()
    }
    #[track_caller]
    fn consent(&mut self, owner: u64) {
        assert!(self.app.file_operation_event(
            owner,
            Event::CrossVolumeNeedsConsent {
                from: vec![self.root.join("source")],
                into: self.root.join("destination"),
            }
        ));
        assert!(self.app.take_drop_receipt().is_none());
    }
    #[track_caller]
    fn operation(&mut self) -> Request {
        let mut operations = self.app.take_requests_matching(|request| match request {
            Request::FileOperation(operation) => Some(operation.into_parts().1),
            _ => None,
        });
        assert_eq!(operations.len(), 1, "one drop asks for one operation");
        operations.pop().unwrap()
    }
}

#[test]
fn admission_progress_and_unrelated_results_never_finish_a_drop() {
    let mut f = Fixture::new();
    f.app.drop_action = DropAction::Copy;
    let owner = f.adopt();
    assert!(f.app.take_drop_receipt().is_none());
    assert!(f
        .app
        .file_operation_event(owner, Event::Progress { percent: 100 }));
    assert!(f.app.take_drop_receipt().is_none());
    assert!(!f
        .app
        .file_operation_event(owner + 1, Event::Done(Outcome::default())));
    assert!(f.app.take_drop_receipt().is_none());
    assert!(f
        .app
        .file_operation_event(owner, Event::Done(Outcome::default())));
    assert_eq!(f.app.take_drop_receipt(), Some((owner, true)));
    assert!(f.app.take_drop_receipt().is_none());
}

#[test]
fn cross_volume_confirmation_chains_new_work_without_finishing_the_old_drop() {
    let mut f = Fixture::new();
    let owner = f.adopt();
    f.consent(owner);
    f.app.dialog = None;
    f.app
        .confirm_cross_volume(vec![f.root.join("source")], f.root.join("destination"));
    let active = f.app.pending_file_identity().unwrap();
    assert_ne!(owner, active);
    assert!(!f
        .app
        .file_operation_event(owner, Event::Done(Outcome::default())));
    assert!(f.app.take_drop_receipt().is_none());
    assert!(f.app.file_operation_event(
        active,
        Event::Done(outcome("controlled partial completion", true))
    ));
    assert_eq!(f.app.take_drop_receipt(), Some((owner, false)));
}

#[test]
fn consent_cancellation_is_failure_to_the_source_even_if_the_view_says_finished() {
    let mut f = Fixture::new();
    let owner = f.adopt();
    f.consent(owner);
    f.app.cross_volume_cancelled();
    assert_eq!(f.app.take_drop_receipt(), Some((owner, false)));
    assert!(!f
        .app
        .file_operation_event(owner, Event::Done(Outcome::default())));
}

#[test]
fn send_failure_and_worker_retirement_retire_only_an_admitted_drop() {
    for lost in [false, true] {
        let mut f = Fixture::new();
        let owner = f.adopt();
        if lost {
            f.app.worker_stopped(WorkerSource::File);
        } else {
            let request = Request::FileOperation(f.app.take_file_op());
            assert!(f.app.file_operation_send_failed(&request));
        }
        assert_eq!(f.app.take_drop_receipt(), Some((owner, false)));
    }
    let mut f = Fixture::new();
    assert!(f.app.adopt_drop(Vec::new()).is_none());
    assert!(f.app.take_drop_receipt().is_none());
}

#[test]
fn stop_and_close_refuse_once_even_when_success_arrives_afterward() {
    for closing in [false, true] {
        let mut f = Fixture::new();
        f.app.drop_action = DropAction::Copy;
        let owner = f.adopt();
        if closing {
            f.app.abandon_drop();
            assert!(!f.app.request_file_close());
        } else {
            assert!(f.app.cancel_file_operation());
        }
        assert_eq!(f.app.take_drop_receipt(), Some((owner, false)));
        assert!(f
            .app
            .file_operation_event(owner, Event::Done(Outcome::default())));
        assert!(f.app.take_drop_receipt().is_none());
    }
}

#[test]
fn a_move_takes_what_lies_elsewhere_and_leaves_what_is_already_there() {
    let mut f = Fixture::new();
    let destination = f.root.join("destination");
    f.app.dropping = Some((f.target("destination"), DropAction::Move));
    assert!(f
        .app
        .adopt_drop(vec![
            destination.join("already-here"),
            f.root.join("source"),
            destination.join("here-too"),
            f.root.join("other/source"),
        ])
        .is_some());
    assert_eq!(
        f.operation(),
        Request::MoveMany {
            from: vec![f.root.join("source"), f.root.join("other/source")],
            into: destination.clone(),
        }
    );

    // A copy into the folder things already lie in makes second ones.
    let mut f = Fixture::new();
    let destination = f.root.join("destination");
    f.app.dropping = Some((f.target("destination"), DropAction::Copy));
    let from = vec![destination.join("already-here"), f.root.join("source")];
    assert!(f.app.adopt_drop(from.clone()).is_some());
    assert_eq!(
        f.operation(),
        Request::CopyMany {
            from,
            into: destination,
        }
    );
}

#[test]
fn a_prepared_move_of_nothing_but_entries_already_there_is_given_back_whole() {
    let mut f = Fixture::new();
    let destination = f.root.join("destination");
    f.app.drop_target = Some(f.target("destination"));
    f.app.drag_action(DropAction::Move);
    assert!(f.app.drop_began());
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
    let paths = (0..6000)
        .map(|index| destination.join(format!("item-{index}")))
        .collect::<Vec<_>>();
    let allocation = paths.as_ptr();
    let prepared = f.app.drop_preparation().unwrap().prepare(paths).unwrap();
    let returned = match f.app.adopt_prepared_drop(prepared) {
        Err(returned) => returned,
        Ok(_) => panic!("there is nothing to move"),
    };
    assert_eq!(returned.paths().as_ptr(), allocation);
    assert_eq!(returned.paths().len(), 6000);
    assert!(f.app.take_requests().is_empty());
    assert!(!f.app.file_operation_pending());
    assert!(f.app.take_drop_receipt().is_none());
    cleanup.retire(returned);
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn prepared_drop_returns_busy_ownership_and_moves_the_vector_with_complete_detail() {
    let mut f = Fixture::new();
    let target = DropTarget {
        into: f.root.join("destination"),
        name: "destination".repeat(512),
        mark: None,
    };
    let paths = || {
        (0..6000)
            .map(|index| f.root.join(format!("item-{index:06}")))
            .collect::<Vec<_>>()
    };
    let expected = format!(
        "{}\n{}",
        paths()
            .iter()
            .map(|path| crate::files::display_name(path))
            .collect::<Vec<_>>()
            .join("\n"),
        target.into.display()
    );
    f.app.drop_target = Some(target.clone());
    f.app.drag_action(DropAction::Copy);
    assert!(f.app.drop_began());
    let cleanup = seeddesk_app_ui::clipboard::ContentRetirement::acquire().unwrap();
    let payload = paths();
    let allocation = payload.as_ptr();
    let prepared = f.app.drop_preparation().unwrap().prepare(payload).unwrap();
    f.app.ask(Request::Copy {
        from: f.root.join("other"),
        into: f.root.path.clone(),
    });
    let other = f.app.pending_file_identity().unwrap();
    let returned = match f.app.adopt_prepared_drop(prepared) {
        Err(returned) => returned,
        Ok(_) => panic!("a competing operation refuses the decoded drop"),
    };
    assert_eq!(returned.paths().as_ptr(), allocation);
    assert_eq!(
        returned.presentation.detail.as_deref(),
        Some(expected.as_str())
    );
    cleanup.retire(returned);
    assert!(f.app.take_drop_receipt().is_none());
    assert!(f
        .app
        .file_operation_event(other, Event::Done(Outcome::default())));
    f.app.take_requests();

    // A fresh drop is admitted; its complete description was prepared before
    // the UI takes the answer, and its original vector is the worker request.
    f.app.drop_target = Some(target);
    assert!(f.app.drop_began());
    let payload = paths();
    let allocation = payload.as_ptr();
    let prepared = f.app.drop_preparation().unwrap().prepare(payload).unwrap();
    assert!(f.app.adopt_prepared_drop(prepared).is_ok());
    assert_eq!(f.app.busy_detail.as_deref(), Some(expected.as_str()));
    let Request::CopyMany { from, .. } = f.app.take_admitted_file_request() else {
        panic!("the captured Copy action")
    };
    assert_eq!(from.as_ptr(), allocation);
    assert_eq!(from.len(), 6000);
    for (index, path) in from.iter().enumerate() {
        assert_eq!(path, &f.root.join(format!("item-{index:06}")));
    }
    crate::owned_work::finish_retirements_for_test();
}

#[test]
fn a_second_drop_cannot_replace_a_destination_whose_payload_is_still_arriving() {
    let mut f = Fixture::new();
    let target = f.target("first");
    f.app.drop_target = Some(target.clone());
    f.app.drag_action(DropAction::Copy);
    assert!(f.app.drop_began());
    f.app.drop_target = Some(f.target("replacement"));
    f.app.drag_action(DropAction::Move);
    assert!(!f.app.drop_began());
    let (kept, action) = f.app.dropping.as_ref().unwrap();
    assert_eq!(kept.into, target.into);
    assert_eq!(
        *action,
        DropAction::Copy,
        "the refused drop keeps the first agreement"
    );
}

#[test]
fn a_newer_drag_hovering_cannot_change_what_a_pending_drop_does() {
    for (agreed, hovering) in [
        (DropAction::Copy, DropAction::Move),
        (DropAction::Move, DropAction::Copy),
    ] {
        let mut f = Fixture::new();
        let first = f.target("first");
        f.app.drop_target = Some(first.clone());
        f.app.drag_action(agreed);
        assert!(f.app.drop_began());

        // While the first payload is still arriving, another drag stands
        // over the window with the other action and leaves without a drop.
        f.app.drop_target = Some(f.target("hovered"));
        f.app.drag_action(hovering);
        assert_eq!(
            f.app.drop_action(),
            hovering,
            "hover feedback follows the new drag"
        );
        f.app.drag_left();

        let source = f.root.join("source");
        f.app.adopt_drop(vec![source.clone()]).unwrap();
        let expected = match agreed {
            DropAction::Copy => Request::CopyMany {
                from: vec![source],
                into: first.into,
            },
            DropAction::Move => Request::MoveMany {
                from: vec![source],
                into: first.into,
            },
        };
        assert_eq!(f.operation(), expected);
        assert_eq!(
            f.app.drop_action(),
            hovering,
            "the pending drop leaves hover alone"
        );
    }
}

#[test]
fn a_failed_or_abandoned_drop_leaves_no_agreement_for_the_next() {
    for abandon in [false, true] {
        let mut f = Fixture::new();
        f.app.drop_target = Some(f.target("first"));
        f.app.drag_action(DropAction::Copy);
        assert!(f.app.drop_began());
        if abandon {
            f.app.abandon_drop();
        } else {
            f.app.drop_failed("What was dropped could not be read.");
        }
        assert!(f.app.dropping.is_none());

        // The next drop carries its own agreement and destination.
        let second = f.target("second");
        f.app.drop_target = Some(second.clone());
        f.app.drag_action(DropAction::Move);
        assert!(f.app.drop_began());
        let source = f.root.join("source");
        f.app.adopt_drop(vec![source.clone()]).unwrap();
        assert_eq!(
            f.operation(),
            Request::MoveMany {
                from: vec![source],
                into: second.into,
            }
        );
    }
}

#[track_caller]
fn landing(app: &mut App, area: crate::geom::Rect) -> Option<DropTarget> {
    app.drag_left();
    app.drag_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
    app.drop_target().cloned()
}

#[track_caller]
fn dropped(app: &mut App, path: PathBuf) -> Request {
    assert!(app.drop_began());
    app.adopt_drop(vec![path]).expect("the drop is taken");
    app.take_admitted_file_request()
}

#[test]
fn a_drop_on_a_step_of_the_path_goes_into_that_folder_but_not_on_the_open_one() {
    let root = Directory::new("drop-crumb");
    let open = root.join("outer/inner");
    std::fs::create_dir_all(&open).unwrap();
    let mut app = crate::test_helpers::fixture_app_at(&root.path, &open);
    app.resized(1400, 700);
    let crumbs = app.layout_now().toolbar.crumbs;
    let (last, before) = (crumbs.len() - 1, crumbs.len() - 2);
    let target = landing(&mut app, crumbs[before].0).expect("a folder to land in");
    assert_eq!(target.into, root.join("outer"));
    assert_eq!(target.name, "outer");
    assert_eq!(target.mark, Some(Target::Crumb(before)));
    let pixels = crate::test_helpers::render_pixels(&app, true);
    assert!(crate::test_helpers::carries_colour(
        &pixels,
        &app,
        crumbs[before].0,
        crate::theme::drop_target()
    ));
    let source = open.join("source");
    assert_eq!(
        dropped(&mut app, source.clone()),
        Request::MoveMany {
            from: vec![source],
            into: root.join("outer"),
        }
    );
    app.busy = None;
    assert_eq!(landing(&mut app, crumbs[last].0), None);
}

#[test]
fn a_drop_on_another_tab_goes_into_its_folder_and_on_a_trash_tab_into_trash() {
    let root = Directory::new("drop-tab");
    std::fs::create_dir(root.join("other")).unwrap();
    let mut app = crate::test_helpers::fixture_app(&root.path);
    app.open_tab(PathBuf::from(crate::trash::VIEW), false);
    app.open_tab(root.join("other"), false);
    let strip = app.layout_now().tabs.unwrap();
    let tab = |index: usize| strip.slot(index).unwrap().visible;

    assert_eq!(landing(&mut app, tab(0)), None, "the shown tab is here");
    let target = landing(&mut app, tab(2)).expect("the Trash tab");
    assert!(target.trash());
    assert_eq!(target.mark, Some(Target::Tab(2)));
    let _ = crate::test_helpers::render_pixels(&app, true);
    app.drag_action(DropAction::Copy);
    assert!(!app.drop_began(), "nothing is copied to Trash");
    app.drag_action(DropAction::Move);
    landing(&mut app, tab(2));
    let source = root.join("source");
    assert_eq!(
        dropped(&mut app, source.clone()),
        Request::DeleteMany {
            paths: vec![source.clone()]
        }
    );

    let mut app = crate::test_helpers::fixture_app(&root.path);
    app.open_tab(root.join("other"), false);
    let close = app.layout_now().tabs.unwrap().slot(1).unwrap().visible;
    let target = landing(&mut app, close).expect("the other tab");
    assert_eq!(target.into, root.join("other"));
    app.drag_action(DropAction::Copy);
    assert_eq!(
        dropped(&mut app, source.clone()),
        Request::CopyMany {
            from: vec![source],
            into: root.join("other"),
        }
    );
    assert_eq!(app.shown_tab(), 0);
}

#[test]
fn a_drop_on_a_mounted_device_goes_to_its_root_unless_it_takes_no_changes() {
    let mut model = crate::app::tests::device_model();
    for read_only in [false, true] {
        let (_root, mut app) = dir_app("drop-volume");
        app.resized(1000, 900);
        for volume in &mut model.volumes {
            volume.read_only = read_only;
        }
        app.deliver_removable(model.clone());
        let row = |app: &App, title: &str| {
            let index = app.volumes.iter().position(|row| row.title == title);
            (
                index.unwrap(),
                app.layout_now().sidebar.volumes[index.unwrap()],
            )
        };
        let (index, stick) = row(&app, "STICK");
        for area in [stick.title, stick.action] {
            let target = landing(&mut app, area);
            assert_eq!(
                target.map(|target| (target.into, target.mark)),
                (!read_only).then(|| (
                    PathBuf::from("/media/seedtest/STICK"),
                    Some(Target::Volume(index))
                ))
            );
        }
        let _ = crate::test_helpers::render_pixels(&app, true);
        let (_, locked) = row(&app, "SECRET");
        assert_eq!(landing(&mut app, locked.title), None, "nothing is mounted");
    }
}
