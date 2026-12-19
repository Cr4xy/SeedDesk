//! Ticketed recovery copy contract: stored only if written, failed if writing failed or stopped
//! first, superseded if a newer copy or clear replaced it before starting.
//! Tests synchronize on the writer's wake signal rather than sleeps.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use super::recovery::{Autosave, Description, Receipt};
use crate::test_support::Directory;

fn waking(directory: Option<std::path::PathBuf>) -> (Autosave, Receiver<()>) {
    let mut autosave = Autosave::in_directory(directory);
    let (woke, wakes) = mpsc::channel();
    let woke = std::sync::Mutex::new(woke);
    autosave.wake_with(Arc::new(move || {
        let _ = woke.lock().unwrap().send(());
    }));
    (autosave, wakes)
}

fn held(
    bytes: &'static [u8],
) -> (
    impl FnOnce() -> Result<Vec<u8>, String> + Send,
    Receiver<()>,
    Sender<()>,
) {
    let (started, starts) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let encode = move || {
        started.send(()).unwrap();
        released.recv().unwrap();
        Ok(bytes.to_vec())
    };
    (encode, starts, release)
}

#[test]
fn a_ticketed_copy_is_stored_or_failed_exactly_as_the_writer_answers() {
    let directory = Directory::new("autosave-ticket-answers");
    let (mut autosave, wakes) = waking(Some(directory.join("unsaved")));
    let stored = autosave.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    wakes.recv().unwrap();
    assert_eq!(autosave.receipt(&stored), Receipt::Stored);
    let refused = autosave.store_ticketed(Description::default(), || Err("encoding failed".into()));
    wakes.recv().unwrap();
    assert_eq!(
        autosave.receipt(&refused),
        Receipt::Failed("encoding failed".into())
    );
    assert_eq!(autosave.take_error().as_deref(), Some("encoding failed"));
    autosave.finish_for_test();

    let blocked = Directory::new("autosave-ticket-storage");
    seeddesk_atomic_file::write(blocked.join("in-the-way"), b"a file").unwrap();
    let (mut autosave, wakes) = waking(Some(blocked.join("in-the-way/unsaved")));
    let failed = autosave.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    wakes.recv().unwrap();
    assert!(matches!(autosave.receipt(&failed), Receipt::Failed(_)));
    autosave.finish_for_test();

    let (mut nowhere, _) = waking(None);
    let refused = nowhere.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    assert!(matches!(nowhere.receipt(&refused), Receipt::Failed(_)));
}

#[test]
fn a_copy_replaced_before_it_started_is_superseded_and_only_its_own_answer_counts() {
    let directory = Directory::new("autosave-ticket-superseded");
    let (mut autosave, wakes) = waking(Some(directory.join("unsaved")));
    let (encode, starts, release_first) = held(b"first");
    let first = autosave.store_ticketed(Description::default(), encode);
    starts.recv().unwrap();
    let second = autosave.store_ticketed(Description::default(), || Ok(b"second".to_vec()));
    let (encode, third_starts, release_third) = held(b"third");
    let third = autosave.store_ticketed(Description::default(), encode);
    assert_eq!(autosave.receipt(&second), Receipt::Superseded);
    assert_eq!(autosave.receipt(&first), Receipt::Pending);
    assert_eq!(autosave.receipt(&third), Receipt::Pending);
    release_first.send(()).unwrap();
    wakes.recv().unwrap();
    assert_eq!(autosave.receipt(&first), Receipt::Stored);
    assert_eq!(autosave.receipt(&third), Receipt::Pending);
    third_starts.recv().unwrap();
    release_third.send(()).unwrap();
    wakes.recv().unwrap();
    assert_eq!(autosave.receipt(&third), Receipt::Stored);
    assert_eq!(
        autosave.receipt(&first),
        Receipt::Superseded,
        "no answered receipt older than a later answer is kept"
    );
    autosave.finish_for_test();
}

#[test]
fn a_clear_supersedes_a_copy_that_has_not_started() {
    let directory = Directory::new("autosave-ticket-clear");
    let (mut autosave, wakes) = waking(Some(directory.join("unsaved")));
    let (encode, starts, release) = held(b"first");
    let first = autosave.store_ticketed(Description::default(), encode);
    starts.recv().unwrap();
    let waiting = autosave.store_ticketed(Description::default(), || Ok(b"second".to_vec()));
    autosave.clear();
    assert_eq!(autosave.receipt(&waiting), Receipt::Superseded);
    release.send(()).unwrap();
    wakes.recv().unwrap();
    assert_eq!(autosave.receipt(&first), Receipt::Stored);
    autosave.finish_for_test();
}

#[test]
fn a_writer_that_stops_first_fails_its_copies_and_still_wakes() {
    let directory = Directory::new("autosave-ticket-stopped");
    let (mut autosave, wakes) = waking(Some(directory.join("unsaved")));
    let (started, starts) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let panicking = autosave.store_ticketed(Description::default(), move || {
        started.send(()).unwrap();
        released.recv().unwrap();
        panic!("the encoder failed");
    });
    starts.recv().unwrap();
    let waiting = autosave.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    release.send(()).unwrap();
    wakes.recv().unwrap();
    assert!(matches!(autosave.receipt(&panicking), Receipt::Failed(_)));
    assert!(matches!(autosave.receipt(&waiting), Receipt::Failed(_)));
    autosave.finish_for_test();
}

#[test]
fn a_ticket_belongs_to_its_own_autosave() {
    let directory = Directory::new("autosave-ticket-foreign");
    let (mut autosave, wakes) = waking(Some(directory.join("one")));
    let (mut other, other_wakes) = waking(Some(directory.join("two")));
    let mine = autosave.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    let theirs = other.store_ticketed(Description::default(), || Ok(b"copy".to_vec()));
    wakes.recv().unwrap();
    other_wakes.recv().unwrap();
    assert_eq!(autosave.receipt(&mine), Receipt::Stored);
    assert_eq!(autosave.receipt(&theirs), Receipt::Superseded);
    autosave.finish_for_test();
    other.finish_for_test();
}
