use super::*;
use crate::test_helpers::german_preferences;
use std::cell::RefCell;

fn sources() -> Vec<PathBuf> {
    ["first", "second", "third"]
        .map(|name| Path::new("/source").join(name))
        .to_vec()
}

fn moved(path: &Path) -> crate::cross_volume::Moved {
    crate::cross_volume::Moved {
        destination: Path::new("/destination").join(path.file_name().unwrap()),
        original_in_trash: None,
        warning: None,
        undo: None,
        metadata_kept: true,
    }
}

#[track_caller]
fn run_batch(
    sources: &[PathBuf],
    history: &mut History,
    cancelled: &AtomicBool,
    mut step: impl FnMut(&Path) -> Result<crate::cross_volume::Moved, String>,
) -> Outcome {
    let events = RefCell::new(Vec::new());
    assert!(run_with(
        sources,
        Path::new("/destination"),
        history,
        &|event| {
            events.borrow_mut().push(event);
            true
        },
        cancelled,
        &mut |source, _, _| step(source),
    ));
    let Event::Done(outcome) = events.borrow().last().unwrap().clone() else {
        panic!("an admitted batch must finish with its outcome");
    };
    outcome
}

#[test]
fn a_batch_failure_keeps_the_completed_prefix_and_never_retries_or_starts_later_items() {
    let sources = sources();
    let mut history = History::default();
    let mut calls = Vec::new();
    let done = run_batch(&sources, &mut history, &AtomicBool::new(false), |source| {
        calls.push(source.to_owned());
        if calls.len() == 2 {
            Err("Copy refused".into())
        } else {
            Ok(moved(source))
        }
    });
    assert_eq!(calls, sources[..2]);
    assert!(done.failed);
    assert!(done.message.contains("Copy refused"));
    assert!(done.message.contains("1 of 3 items confirmed moved"));
    assert!(done
        .message
        .contains("items after this one were not started"));
}

#[test]
fn a_published_copy_with_uncertain_original_is_never_counted_as_a_completed_move() {
    let sources = sources();
    let mut history = History::default();
    let mut calls = Vec::new();
    let done = run_batch(&sources, &mut history, &AtomicBool::new(false), |source| {
        calls.push(source.to_owned());
        let mut result = moved(source);
        result.warning =
            Some("Check the saved original and Trash locations before retrying.".into());
        Ok(result)
    });
    assert_eq!(calls, sources[..1]);
    assert!(done.message.contains("0 of 3 items confirmed moved"));
    assert!(!history.available());
}

#[test]
fn stopping_after_one_move_does_not_touch_the_remaining_items() {
    let sources = sources();
    let mut history = History::default();
    let cancelled = AtomicBool::new(false);
    let mut calls = Vec::new();
    let done = run_batch(&sources, &mut history, &cancelled, |source| {
        calls.push(source.to_owned());
        cancelled.store(true, Ordering::Relaxed);
        Ok(moved(source))
    });
    assert_eq!(calls, sources[..1]);
    assert!(done.message.contains("Stopped moving. 1 of 3"));
}

#[test]
fn a_closed_event_sink_starts_no_transfer() {
    let mut history = History::default();
    assert!(!run_with(
        &sources(),
        Path::new("/destination"),
        &mut history,
        &|_| false,
        &AtomicBool::new(false),
        &mut |_, _, _| {
            panic!("closing the window must not start another transfer");
        }
    ));
}

#[test]
fn moves_whose_undo_could_not_be_kept_finish_with_a_brief_note_not_a_failure() {
    let sources = sources();
    let mut history = History::default();
    let done = run_batch(&sources, &mut history, &AtomicBool::new(false), |source| {
        Ok(moved(source))
    });
    assert!(!done.failed, "every item was moved: {}", done.message);
    assert!(done.brief);
    assert!(done.message.starts_with("Moved 3 items into"));
    assert!(done
        .message
        .contains("Undo is unavailable for /source/first."));
}

#[test]
fn cross_volume_results_follow_the_language() {
    let german = german_preferences();
    let sources = sources();
    let mut history = History::default();
    let done = crate::regional::with_preferences(&german, || {
        run_batch(&sources, &mut history, &AtomicBool::new(false), |source| {
            Ok(moved(source))
        })
    });
    assert!(
        done.message
            .starts_with("3 Einträge nach destination verschoben."),
        "{}",
        done.message
    );
    assert!(
        done.message
            .contains("Für /source/first ist Rückgängig nicht verfügbar."),
        "{}",
        done.message
    );
}

#[test]
fn a_destination_that_kept_no_permissions_or_times_is_said_once_and_the_move_succeeds() {
    let sources = sources();
    let mut history = History::default();
    let done = run_batch(&sources, &mut history, &AtomicBool::new(false), |source| {
        let mut result = moved(source);
        result.metadata_kept = source.ends_with("second");
        Ok(result)
    });
    assert!(!done.failed, "every item was moved: {}", done.message);
    assert!(done.message.starts_with("Moved 3 items into"));
    let note = "The destination cannot keep every permission and modification time";
    assert_eq!(done.message.matches(note).count(), 1, "{}", done.message);
}
