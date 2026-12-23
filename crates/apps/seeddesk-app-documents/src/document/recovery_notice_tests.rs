//! Recovery failures reach the window once each, typed or as plain words
//! from one queue, and their retry belongs to the document that had them.

use std::time::Instant;

use super::tests::kind;
use super::{Autosave, Flow, Recent, RecoveryFailure, RecoveryNotice, RetryRecovery, Step};
use crate::saved::ReadTask;
use crate::test_support::Directory;

fn flow_in(directory: &Directory) -> Flow {
    Flow::keeping(
        kind(),
        Recent::at(directory.join("state/recent-files.json")),
        Autosave::in_directory(Some(directory.join("state/unsaved"))),
    )
}

fn keep(flow: &mut Flow, encode: Result<&'static [u8], &'static str>) {
    flow.keep_copy_checked(move || encode.map(<[u8]>::to_vec).map_err(str::to_owned));
    flow.flush();
}

fn notice(flow: &mut Flow) -> RecoveryNotice {
    flow.take_recovery_notice().expect("a recovery failure")
}

fn crashed_copy(directory: &Directory) {
    let mut crashed = flow_in(directory);
    crashed.changed(Instant::now());
    crashed.keep_copy(b"half a picture".to_vec());
    crashed.flush();
    crashed.finish_recovery_for_test();
}

#[test]
fn each_failure_is_taken_once_from_one_queue_typed_or_as_words() {
    let directory = Directory::new("recovery-notice-queue");
    let mut flow = flow_in(&directory);
    // A window with no document yet, so a failed read of a left copy counts.
    keep(&mut flow, Err("encoding failed"));
    flow.loading_recovery = Some(ReadTask::ready(Err("payload could not be read".into())));
    assert_eq!(flow.poll(), Some((true, Step::Nothing)));
    assert_eq!(
        flow.take_notice().as_deref(),
        Some("payload could not be read")
    );
    let encode = notice(&mut flow);
    assert_eq!(encode.failure, RecoveryFailure::Encode);
    assert_eq!(encode.reason, "encoding failed");
    assert!(flow.take_recovery_notice().is_none());
    assert_eq!(flow.take_notice(), None);
    flow.finish_recovery_for_test();
}

#[test]
fn a_failure_taken_after_a_later_success_is_still_reported_but_needs_no_retry() {
    let directory = Directory::new("recovery-notice-success");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    keep(&mut flow, Err("encoding failed"));
    flow.changed(Instant::now());
    keep(&mut flow, Ok(b"a picture"));
    let failed = notice(&mut flow);
    assert_eq!(failed.failure, RecoveryFailure::Encode);
    assert!(
        !flow.recovery_retry_is_current(&failed.retry),
        "the later copy was written"
    );
    assert_eq!(flow.retry_recovery(&failed.retry), RetryRecovery::Stale);
    assert!(flow.take_recovery_notice().is_none());
    flow.finish_recovery_for_test();
}

#[test]
fn retrying_a_failed_write_captures_afresh_and_reports_its_own_outcome() {
    let directory = Directory::new("recovery-notice-write");
    // A file where the copies' directory should be: nothing can be stored.
    seeddesk_atomic_file::write(directory.join("state"), b"in the way").unwrap();
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    keep(&mut flow, Ok(b"first"));
    let failed = notice(&mut flow);
    assert_eq!(failed.failure, RecoveryFailure::Write);
    assert!(flow.recovery_retry_is_current(&failed.retry));
    // The writer's own delayed retry within one failing episode stays quiet.
    keep(&mut flow, Ok(b"again"));
    assert!(flow.take_recovery_notice().is_none());
    // The person's retry is answered with its outcome.
    assert_eq!(
        flow.retry_recovery(&failed.retry),
        RetryRecovery::CaptureNow
    );
    keep(&mut flow, Ok(b"retried"));
    assert_eq!(notice(&mut flow).failure, RecoveryFailure::Write);
    std::fs::remove_file(directory.join("state")).unwrap();
    assert_eq!(
        flow.retry_recovery(&failed.retry),
        RetryRecovery::CaptureNow
    );
    keep(&mut flow, Ok(b"stored"));
    assert!(flow.take_recovery_notice().is_none());
    assert!(!flow.recovery_retry_is_current(&failed.retry));
    assert_eq!(flow.retry_recovery(&failed.retry), RetryRecovery::Stale);
    flow.finish_recovery_for_test();
}

#[test]
fn a_retry_belongs_to_its_document_and_its_flow() {
    let directory = Directory::new("recovery-notice-context");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    keep(&mut flow, Err("encoding failed"));
    let failed = notice(&mut flow);
    let other_directory = Directory::new("recovery-notice-context-other");
    let mut other = flow_in(&other_directory);
    other.changed(Instant::now());
    keep(&mut other, Err("encoding failed"));
    let theirs = notice(&mut other);
    assert!(other.recovery_retry_is_current(&theirs.retry));
    assert!(!other.recovery_retry_is_current(&failed.retry));
    assert_eq!(other.retry_recovery(&failed.retry), RetryRecovery::Stale);
    assert!(flow.recovery_retry_is_current(&failed.retry));
    flow.started();
    assert!(!flow.recovery_retry_is_current(&failed.retry));
    assert_eq!(flow.retry_recovery(&failed.retry), RetryRecovery::Stale);
    flow.finish_recovery_for_test();
    other.finish_recovery_for_test();
}

#[test]
fn retrying_a_failed_look_or_read_looks_again_and_offers_the_kept_copy() {
    for failure in [RecoveryFailure::Scan, RecoveryFailure::Load] {
        let directory = Directory::new("recovery-notice-discover");
        crashed_copy(&directory);
        let unsaved = directory.join("state/unsaved");
        let mut flow = flow_in(&directory);
        flow.discovery = Some(unsaved.clone());
        match failure {
            RecoveryFailure::Scan => {
                flow.scanning = Some(ReadTask::ready(Err("could not be looked for".into())));
            }
            _ => flow.loading_recovery = Some(ReadTask::ready(Err("could not be read".into()))),
        }
        assert_eq!(flow.poll(), Some((true, Step::Nothing)));
        let failed = notice(&mut flow);
        assert_eq!(failed.failure, failure);
        assert!(flow.question().is_none());
        // Work under way meanwhile: the person's edits do not end the retry.
        flow.changed(Instant::now());
        assert!(flow.recovery_retry_is_current(&failed.retry));
        assert_eq!(
            flow.retry_recovery(&failed.retry),
            RetryRecovery::Resubmitted
        );
        assert!(
            !flow.recovery_retry_is_current(&failed.retry),
            "already looking"
        );
        flow.finish_recovery_scan_for_test();
        assert_eq!(flow.poll(), Some((true, Step::Nothing)));
        flow.finish_recovery_load_for_test();
        assert_eq!(flow.poll(), Some((true, Step::Nothing)));
        let (title, _) = flow.question().expect("the kept copy is offered");
        assert_eq!(title, "Recover unsaved work?");
        assert!(flow.take_recovery_notice().is_none());
        drop(flow);
        crate::document::recovery::finish_drains();
    }
}

#[test]
fn the_window_is_woken_by_the_writer_for_a_failure_and_for_its_retry() {
    let directory = Directory::new("recovery-notice-wake");
    // Copies are kept below a file, where no directory can be made.
    seeddesk_atomic_file::write(directory.join("in-the-way"), b"a file").unwrap();
    let mut flow: Flow = Flow::keeping(
        kind(),
        Recent::at(directory.join("recent-files.json")),
        Autosave::in_directory(Some(directory.join("in-the-way/unsaved"))),
    );
    let (woke, wakes) = std::sync::mpsc::channel();
    flow.wake_recovery_with(std::sync::Arc::new(move || {
        let _ = woke.send(());
    }));
    flow.changed(Instant::now());
    flow.keep_copy(b"a picture".to_vec());
    wakes.recv().expect("the writer wakes the window");
    let failed = notice(&mut flow);
    assert_eq!(failed.failure, RecoveryFailure::Write);
    assert_eq!(
        flow.retry_recovery(&failed.retry),
        RetryRecovery::CaptureNow
    );
    flow.keep_copy(b"a picture".to_vec());
    wakes.recv().expect("and again for the retry");
    assert_eq!(notice(&mut flow).failure, RecoveryFailure::Write);
    flow.finish_recovery_for_test();
}
