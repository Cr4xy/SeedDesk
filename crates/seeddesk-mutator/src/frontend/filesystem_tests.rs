use super::*;
use crate::frontend::headless::HeadlessMutator;

fn after(origin: Instant, millis: u64) -> Instant {
    origin + Duration::from_millis(millis)
}

#[test]
fn a_save_quicker_than_the_delay_never_takes_the_header() {
    seeddesk_test_seal::seal_test!();
    let (mut disk, _executor) = Filesystem::manual();
    let origin = seeddesk_core::clock::behaviour();
    disk.admit(
        "quick".to_owned(),
        crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
        origin,
    );
    assert!(!disk.reveal_label(origin));
    assert!(!disk.reveal_label(after(origin, 499)));
    assert_eq!(disk.label(), None);
    disk.complete("quick");
    assert!(!disk.reveal_label(after(origin, 600)));
    assert_eq!(disk.label(), None);

    disk.admit(
        "poll".to_owned(),
        crate::frontend::filesystem::ProgressLabel::silent(),
        origin,
    );
    assert!(!disk.reveal_label(after(origin, 60_000)));
    assert_eq!(disk.label(), None);
}

#[test]
fn a_slow_save_shows_its_label_long_enough_to_be_read() {
    seeddesk_test_seal::seal_test!();
    let (mut disk, _executor) = Filesystem::manual();
    let origin = seeddesk_core::clock::behaviour();
    disk.admit(
        "slow".to_owned(),
        crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
        origin,
    );
    assert!(!disk.reveal_label(after(origin, 499)));
    assert!(disk.reveal_label(after(origin, 500)));
    assert_eq!(disk.label(), Some("Saving…"));

    disk.complete("slow");
    assert!(!disk.reveal_label(after(origin, 510)));
    assert!(!disk.reveal_label(after(origin, 999)));
    assert_eq!(disk.label(), Some("Saving…"));
    assert!(disk.reveal_label(after(origin, 1000)));
    assert_eq!(disk.label(), None);
}

#[test]
fn a_label_keeps_its_minimum_when_another_slow_save_takes_over() {
    seeddesk_test_seal::seal_test!();
    let (mut disk, _executor) = Filesystem::manual();
    let origin = seeddesk_core::clock::behaviour();
    disk.admit(
        "first".to_owned(),
        crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
        origin,
    );
    disk.admit(
        "second".to_owned(),
        crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading…"),
        after(origin, 100),
    );
    assert!(disk.reveal_label(after(origin, 500)));
    assert_eq!(disk.label(), Some("Saving…"));
    disk.complete("first");
    // The second is due too, but the first label has not stood for its
    // minimum yet, so the text does not change after a single frame.
    assert!(!disk.reveal_label(after(origin, 600)));
    assert_eq!(disk.label(), Some("Saving…"));
    assert!(disk.reveal_label(after(origin, 1000)));
    assert_eq!(disk.label(), Some("Loading…"));
    disk.complete("second");
    assert!(!disk.reveal_label(after(origin, 1499)));
    assert!(disk.reveal_label(after(origin, 1500)));
    assert_eq!(disk.label(), None);
}

#[test]
fn the_window_brings_a_slow_saves_label_up_and_takes_it_down_on_its_own_turns() {
    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let index = desk.store_chat(&"f".repeat(32));
    desk.mutator.select_chat(index);
    // The window's disk lane holds the save until the test runs it.
    desk.mutator
        .filesystem(
            "held-save".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
            || (),
            |_, ()| {},
        )
        .unwrap();
    assert!(desk.mutator.workers.filesystem.pending("held-save"));
    desk.mutator.poll_filesystem();
    assert_eq!(desk.mutator.workers.filesystem.label(), None);
    desk.advance(LABEL_DELAY - Duration::from_millis(1));
    desk.mutator.poll_filesystem();
    assert_eq!(desk.mutator.workers.filesystem.label(), None);

    // The turn on which the save becomes due owes a frame that says so.
    desk.mutator.frames.clear();
    desk.advance(Duration::from_millis(1));
    desk.mutator.poll_filesystem();
    assert_eq!(desk.mutator.workers.filesystem.label(), Some("Saving…"));
    assert!(desk.mutator.frames.is_dirty());
    desk.draw();
    assert_eq!(desk.mutator.last_render_error, None);

    desk.settle_filesystem();
    assert_eq!(desk.mutator.workers.filesystem.label(), Some("Saving…"));
    desk.mutator.frames.clear();
    desk.advance(LABEL_MINIMUM);
    desk.mutator.poll_filesystem();
    assert_eq!(desk.mutator.workers.filesystem.label(), None);
    assert!(desk.mutator.frames.is_dirty());
}

#[test]
fn adopt_hosted_duplicate_selects_and_starts_an_already_discovered_duplicate() {
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    seeddesk_test_seal::seal_test!();
    let mut desk = HeadlessMutator::open();
    let (_server, stream) = UnixStream::pair().unwrap();
    desk.mutator.guardian_hosts = Some(Arc::new(GuardianHostClient {
        connection: Mutex::new(crate::guardian::GuardianHostConnection {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
        }),
        guardian_epoch: "22222222-3333-4444-8555-666666666666".to_owned(),
        recovery_identity: None,
        recovery_problem: None,
        guardian_process: None,
    }));

    let source_identity = "a".repeat(32);
    let duplicate_identity = "b".repeat(32);
    let source_index = desk.store_chat(&source_identity);
    let duplicate_index = desk.store_chat(&duplicate_identity);
    desk.mutator.select_chat(source_index);
    desk.mutator.readiness.sidecars = crate::events::store::DirtyChats::default();
    assert_eq!(desk.mutator.active_chat, Some(source_index));
    assert!(desk.guardian_request().is_none());

    // When the shared store watcher discovers the duplicate before the host's
    // Duplicate IPC reply reaches the frontend, adopting the reply must still
    // select the duplicate, re-read its sidecars, and start its host.
    desk.mutator
        .adopt_hosted_duplicate(&duplicate_identity)
        .unwrap();
    assert_eq!(desk.mutator.active_chat, Some(duplicate_index));
    assert!(
        desk.mutator.chats[duplicate_index]
            .shared
            .host_start_pending
    );
    let start = desk.guardian_request().expect("duplicate host start");
    assert_eq!(start.identity, duplicate_identity);
    assert!(matches!(
        start.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::NewChat,
            ..
        }
    ));
    assert_eq!(
        desk.mutator.readiness.sidecars.pop().as_deref(),
        Some(duplicate_identity.as_str())
    );

    // Repeating adoption while startup is already pending does not enqueue a
    // second start.
    desk.mutator
        .adopt_hosted_duplicate(&duplicate_identity)
        .unwrap();
    assert!(desk.guardian_request().is_none());
}
