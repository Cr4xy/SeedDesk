//! A display that needs a fresh full-reset retained scene asks the desktop
//! for it in the state the next request to the generation carries. A still
//! desktop that asked for no wake-up is woken for it, once, so a display never
//! waits on the broker's renderer for somebody to touch an input device; a
//! session nobody can see is not woken at all. A retained-scene queue that
//! overflowed asks, and wakes, the same way.

use super::*;

#[test]
fn a_retained_scene_reset_wakes_a_still_desktop_once() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.settle();
    assert!(
        session.runtime.desktop_work_idle(),
        "the settled desktop still had work on its way"
    );
    assert!(!session.runtime.desktop_work.asks_for_wake());

    assert!(
        session.runtime.request_visible_scene_reset(),
        "a newly raised visible reset queued no wake-up"
    );
    assert!(
        session.runtime.desktop_work.asks_for_wake(),
        "no wake-up reached the generation without any input"
    );
    assert!(
        !session.runtime.request_visible_scene_reset(),
        "a reset already asked for queued a second wake-up"
    );
    assert!(
        session.runtime.request_capture_scene_reset(),
        "a newly raised capture reset queued no wake-up"
    );
    assert!(!session.runtime.request_capture_scene_reset());
    session.await_desktop_answers();
    assert!(session.generation_failure().is_none());
    let history = &session.runtime.wayland.retained_scene_history;
    assert!(
        !history.visible_reset_requested(),
        "the woken desktop never answered with a fresh full-reset visible scene"
    );
    assert!(
        !history.capture_reset_requested(),
        "the woken desktop never answered with a fresh full-reset capture scene"
    );
}

#[test]
fn an_overflowing_retained_scene_queue_wakes_a_still_desktop_for_a_full_reset() {
    use crate::compositor::rendering::daemon_host::{
        PendingSceneDeltas, MAX_QUEUED_RETAINED_DELTAS,
    };
    use seeddesk_core::renderer_protocol::ScenePlaneKind;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.settle();
    assert!(session.runtime.desktop_work_idle());
    let adopted = session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .retained_scene
        .clone()
        .expect("the settled desktop carries no visible retained scene");
    let scene_id = adopted.scene_id;

    let history = &mut session.runtime.wayland.retained_scene_history;
    let mut revision = adopted.revision.saturating_add(1_000);
    while history.queued(ScenePlaneKind::Normal, false, scene_id) < MAX_QUEUED_RETAINED_DELTAS {
        let delta = crate::desktop_protocol::RetainedScenePayload {
            revision,
            is_full_reset: false,
            ..adopted.clone()
        };
        assert!(
            !history.record(ScenePlaneKind::Normal, false, &delta),
            "the queue overflowed before it held {MAX_QUEUED_RETAINED_DELTAS} deltas"
        );
        revision += 1;
    }
    assert!(!history.visible_reset_requested());

    // The next visible payload the broker adopts, here from the answer to a
    // capture reset, overflows the queue. That alone must wake the still
    // desktop again, which answers with a fresh full-reset visible scene.
    assert!(session.runtime.request_capture_scene_reset());
    session.await_desktop_answers();
    assert!(session.generation_failure().is_none());
    let history = &session.runtime.wayland.retained_scene_history;
    assert!(!history.capture_reset_requested());
    assert!(
        !history.visible_reset_requested(),
        "the overflow left a reset asked for that no desktop answer delivered"
    );
    let PendingSceneDeltas::Deltas(deltas) =
        history.pending_for_daemon(ScenePlaneKind::Normal, false, scene_id, None)
    else {
        panic!("a fresh daemon found no full reset to start from after the overflow");
    };
    assert!(
        deltas[0].payload.is_full_reset,
        "a fresh daemon's catch-up does not start from a full reset"
    );
    let synthetic = adopted.revision.saturating_add(1_000)..revision;
    assert!(
        deltas
            .iter()
            .all(|delta| !synthetic.contains(&delta.payload.revision)),
        "the queue never overflowed: deltas from before it are still pending"
    );
}

#[test]
fn a_retained_scene_reset_does_not_wake_a_session_nobody_can_see() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.settle();
    session.switch_away(2);
    session.await_desktop_answers();
    assert!(!session.runtime.desktop_work.asks_for_wake());
    assert!(
        !session.runtime.request_visible_scene_reset(),
        "a session switched away from was woken"
    );
    assert!(!session.runtime.desktop_work.asks_for_wake());
    assert!(
        session
            .runtime
            .wayland
            .retained_scene_history
            .visible_reset_requested(),
        "the reset was not kept for when the session comes back"
    );
}
