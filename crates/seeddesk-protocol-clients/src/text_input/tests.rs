use super::*;
use seeddesk_text::composition::{CursorRectangle, Target};
fn context(id: u64, revision: u64) -> Context {
    Context {
        target: Target {
            identity: id,
            revision,
        },
        purpose: Purpose::Normal,
        sensitive: false,
        cursor_rectangle: CursorRectangle::default(),
        surrounding: None,
    }
}
#[test]
fn serial_attests_target_and_revision_and_completed_batches_are_taken_once() {
    let mut state = ProtocolState::default();
    state.set_context(Some(context(1, 1)), false);
    let old = state.serial();
    state.commit(Some("old".into()));
    state.set_context(Some(context(2, 1)), false);
    assert!(state.done(old).is_none());
    state.commit(Some("界".into()));
    let serial = state.serial();
    let tx = state.done(serial).unwrap();
    assert_eq!(
        tx.target,
        Target {
            identity: 2,
            revision: 1
        }
    );
    assert_eq!(tx.update.commit.as_deref(), Some("界"));
    assert!(state.done(serial).unwrap().update.preedit.is_none());
    state.set_context(Some(context(2, 2)), false);
    assert!(state.done(serial).is_none());
}
#[test]
fn malformed_batch_sensitive_enable_and_idle_commits_do_nothing() {
    let mut state = ProtocolState::default();
    let c = context(1, 1);
    assert!(state.set_context(Some(c.clone()), false));
    assert!(!state.set_context(Some(c.clone()), false));
    state.commit(Some("discard whole batch".into()));
    state.preedit(Some("界".into()), 1, 3);
    assert!(state.done(state.serial()).is_none());
    let mut secret = c;
    secret.sensitive = true;
    state.set_context(Some(secret), false);
    assert!(state.context().is_none());
    state.commit(Some("no secret".into()));
    assert!(state.done(state.serial()).is_none());
}

#[test]
fn consecutive_same_serial_batches_and_clear_only_done_are_legitimate() {
    let mut state = ProtocolState::default();
    state.set_context(Some(context(1, 1)), false);
    let serial = state.serial();
    for text in ["n", "ni", "你"] {
        state.preedit(Some(text.into()), 0, text.len() as i32);
        assert_eq!(
            state.done(serial).unwrap().update.preedit.unwrap().text,
            text
        );
    }
    assert_eq!(state.done(serial).unwrap().update, Update::default());
}

#[path = "wire_tests.rs"]
mod wire_tests;

#[test]
fn geometry_only_requests_do_not_invalidate_batches_for_the_same_edit_epoch() {
    let mut state = ProtocolState::default();
    let original = context(4, 7);
    state.set_context(Some(original.clone()), false);
    let old = state.serial();
    let mut scrolled = original;
    scrolled.cursor_rectangle.y = 40;
    state.set_context(Some(scrolled), false);
    state.preedit(Some("界".into()), 0, 3);
    assert_eq!(state.done(old).unwrap().update.preedit.unwrap().text, "界");
    state.set_context(Some(context(4, 8)), false);
    state.commit(Some("old".into()));
    assert!(state.done(old).is_none());
}

#[test]
fn serial_interval_keeps_lagging_geometry_batches_and_handles_wrap() {
    let mut state = ProtocolState {
        serial: u32::MAX - 1,
        ..ProtocolState::default()
    };
    let mut c = context(1, 1);
    state.set_context(Some(c.clone()), false);
    let start = state.serial();
    assert_eq!(start, u32::MAX);
    for y in 1..200 {
        c.cursor_rectangle.y = y;
        state.set_context(Some(c.clone()), false);
    }
    assert_eq!(state.serial(), 198);
    state.preedit(Some("界".into()), 0, 3);
    assert!(state.done(start).is_some());
    state.commit(Some("before epoch".into()));
    assert!(state.done(start.wrapping_sub(1)).is_none());
    c.target.revision += 1;
    state.set_context(Some(c), false);
    state.commit(Some("old epoch".into()));
    assert!(state.done(start).is_none());
}

#[test]
fn target_source_and_withdrawal_discard_partial_batches_but_geometry_preserves_them() {
    let mut state = ProtocolState::default();
    let first = context(1, 1);
    state.set_context(Some(first.clone()), false);
    state.commit(Some("old target".into()));
    state.delete(3, 2);
    state.set_context(Some(context(2, 1)), false);
    state.preedit(Some("new".into()), 0, 3);
    let update = state.done(state.serial()).unwrap().update;
    assert_eq!(update.commit, None);
    assert_eq!((update.delete_before, update.delete_after), (0, 0));
    assert_eq!(update.preedit.unwrap().text, "new");
    state.commit(Some("old source".into()));
    state.preedit(Some("界".into()), 1, 3);
    state.set_context(Some(context(2, 2)), false);
    state.commit(Some("fresh".into()));
    assert_eq!(
        state.done(state.serial()).unwrap().update.commit.as_deref(),
        Some("fresh")
    );
    state.commit(Some("withdrawn".into()));
    state.set_context(None, false);
    state.set_context(Some(first.clone()), false);
    assert_eq!(
        state.done(state.serial()).unwrap().update,
        Update::default()
    );
    state.commit(Some("keep geometry".into()));
    let old = state.serial();
    let mut moved = first;
    moved.cursor_rectangle.x += 10;
    state.set_context(Some(moved), false);
    assert_eq!(
        state.done(old).unwrap().update.commit.as_deref(),
        Some("keep geometry")
    );
}

#[test]
fn acknowledgement_is_shared_once_only_after_matching_done_and_cleared_on_epoch_reset() {
    let mut state = ProtocolState::default();
    state.set_context(Some(context(1, 1)), false);
    let first = state.serial();
    state.done(first).unwrap();
    assert!(state.take_acknowledgement());
    assert!(!state.take_acknowledgement());
    let mut moved = context(1, 1);
    moved.cursor_rectangle.x = 9;
    state.set_context(Some(moved), false);
    state.done(first).unwrap();
    assert!(!state.take_acknowledgement());
    state.done(state.serial()).unwrap();
    state.set_context(Some(context(2, 1)), false);
    assert!(!state.take_acknowledgement());
    state.done(state.serial()).unwrap();
    state.reset();
    assert!(!state.take_acknowledgement());
}

#[test]
fn long_commits_have_no_local_size_cap_but_nul_invalidates_the_batch() {
    let mut state = ProtocolState::default();
    state.set_context(Some(context(1, 1)), false);
    let commit = "界".repeat(30_000);
    state.commit(Some(commit.clone()));
    assert_eq!(
        state.done(state.serial()).unwrap().update.commit,
        Some(commit)
    );
    state.commit(Some("invalid\0text".into()));
    assert!(state.done(state.serial()).is_none());
}
