//! A desktop generation that stops answering, end to end on a headless
//! session: the broker never waits in an exchange with it, so programs go on
//! being served and the permanent reload key goes on working, while what the
//! generation has to decide waits for it.
//!
//! The generation is stopped with `SIGSTOP`, which is what a generation stuck
//! in a loop, or descheduled for good, looks like from the broker: it reads
//! nothing and answers nothing. Nothing here measures time: what the broker
//! does meanwhile is observed turn by turn, and the one deadline these
//! scenarios cross — how long a reload waits for an answer already on its way
//! — is the response watchdog, put on the session's clock and moved by the
//! test.

use super::generations::{process_exists, Bundle};
use super::probe::*;
use super::*;

fn typing_into_a_program(session: &mut HeadlessSession) -> (Probe, usize, u64) {
    let (mut editor, window) =
        session.open_window_as(ProbeIdentity::new("editor", 1), "Editor", (600, 400));
    let id = session.click_window_titled("Editor");
    session.roundtrip(&mut editor);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    (editor, window, id)
}

/// Lets a stopped generation run again on every exit path, so a failed
/// assertion never leaves the session's teardown waiting on it.
pub(super) struct ResumeOnDrop(libc::pid_t);

impl Drop for ResumeOnDrop {
    fn drop(&mut self) {
        // SAFETY: the generation is this test's own child, in this test's
        // own PID namespace; signalling one that has gone does nothing.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

impl HeadlessSession {
    pub(super) fn stop_generation(&self) -> ResumeOnDrop {
        let generation = self.generation_process_id();
        // SAFETY: as in `ResumeOnDrop`.
        assert_eq!(unsafe { libc::kill(generation, libc::SIGSTOP) }, 0);
        ResumeOnDrop(generation)
    }

    /// Presses or releases a key and runs the broker until it has taken the
    /// key from its input thread, without waiting for anything the generation
    /// is asked about it.
    pub(super) fn key_unanswered(&mut self, evdev_code: u32, pressed: bool) {
        self.key_unanswered_on(HEADLESS_KEYBOARD, evdev_code, pressed);
    }
    pub(super) fn key_unanswered_on(&mut self, device: &str, evdev_code: u32, pressed: bool) {
        let key = self.post_key_on(device, evdev_code, pressed);
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        // The broker records a physical key the moment it takes it, before
        // anything is asked of the generation.
        while self
            .runtime
            .pressed_keys
            .get(device)
            .is_some_and(|keys| keys.contains(&key))
            != pressed
        {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the broker never took the key from its input thread"
            );
            self.turn(Some(Duration::from_millis(10)));
        }
    }

    /// Waits without turning the event loop until the generation's answer is in flight to the
    /// unread broker socket. Lets subsequent clock advances precede broker processing, simulating a
    /// slow broker loop turn.
    pub(super) fn await_unread_answer(&self) {
        let answers = self
            .runtime
            .wayland
            .desktop
            .response_descriptor()
            .expect("the generation's response pipe can be watched");
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            let mut ready = libc::pollfd {
                fd: answers.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd naming a descriptor this function owns.
            if unsafe { libc::poll(&raw mut ready, 1, 10) } > 0 {
                return;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the generation never answered the request it was handed"
            );
        }
    }

    /// Moves the pointer to `point`, as an absolute device would, and runs
    /// the broker until it has taken the motion, without waiting for anything
    /// the generation is asked.
    pub(super) fn move_pointer_unanswered(&mut self, point: crate::model::Point) {
        let (time, _) = self.input_time();
        let moved = self
            .runtime
            .wayland
            .physical_pointer
            .set_absolute(point.x, point.y)
            .expect("the pointer moves");
        self.input
            .send(InputMessage::PointerMoved {
                moved: Some(moved),
                relative: None,
                time,
            })
            .expect("the headless input thread is gone");
        self.turn_until("the broker to take the motion", |session| {
            session.runtime.model.pointer() == point
        });
    }

    /// Presses or releases `button` where the pointer is, as a device would,
    /// and runs the broker until its set of held buttons shows the change,
    /// without waiting for anything the generation is asked.
    pub(super) fn pointer_button_unanswered(&mut self, button: u32, pressed: bool) {
        let message = self.pointer_button_message(button, pressed);
        self.input
            .send(message)
            .expect("the headless input thread is gone");
        self.turn_until("the broker to take the button", |session| {
            session
                .runtime
                .wayland
                .pressed_pointer_buttons
                .contains(&button)
                == pressed
        });
    }

    /// Sends `notches` wheel turns then moves the pointer to `then`, turning the broker until it
    /// takes the motion without waiting for the generation. Because input drains in order, seeing
    /// the motion guarantees the wheel event was also taken.
    pub(super) fn pointer_wheel_unanswered(&mut self, notches: i32, then: crate::model::Point) {
        let message = self.pointer_wheel_message(notches);
        self.input
            .send(message)
            .expect("the headless input thread is gone");
        self.move_pointer_unanswered(then);
    }

    /// Runs the broker, without waiting for the generation, until `done`.
    pub(super) fn turn_until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        while !done(self) {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung waiting for {what}"
            );
            self.turn(Some(Duration::from_millis(10)));
        }
    }
}

/// While the generation is stopped, the broker keeps serving client rendering/frame callbacks and
/// holds typed keys (neither dropping them nor leaking them before shortcut arbitration). Once the
/// generation resumes, the client receives press then release in order.
#[test]
fn a_stopped_generation_holds_typing_while_the_broker_goes_on_serving_programs() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut editor, window, _) = typing_into_a_program(&mut session);
    let typed = editor.keys().len();

    let stopped = session.stop_generation();
    session.key_unanswered(keys::A, true);
    session.key_unanswered(keys::A, false);
    assert!(
        !session.runtime.desktop_work_idle(),
        "the stopped generation was not asked about the key"
    );

    let drawn = editor.state.windows[window].frames_done;
    for _ in 0..3 {
        session.clock().advance(Duration::from_millis(17));
        editor.draw_frame_without_the_generation(&mut session, window);
    }
    session.roundtrip_without_the_generation(&mut editor);
    assert!(
        editor.state.windows[window].frames_done >= drawn + 3,
        "the program was not told to draw its next frame while the generation was stopped: \
         {} frames after {drawn}",
        editor.state.windows[window].frames_done
    );
    assert_eq!(
        editor.keys().len(),
        typed,
        "a key reached the program before the desktop decided it was not a shortcut"
    );

    drop(stopped);
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.keys()[typed..],
        [(keys::A, true), (keys::A, false)],
        "the program was not given the held key once the desktop answered"
    );
}

/// Guards against doubled letters on loaded machines from key-repeat if a release waits on a
/// stopped generation: client-owned presses deliver their release immediately since the desktop
/// never claims them. The generation is still notified once it answers, and the client receives the
/// release only once.
#[test]
fn a_release_the_program_is_owed_does_not_wait_for_the_generation() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut editor, _, _) = typing_into_a_program(&mut session);
    let typed = editor.keys().len();

    session.key_unanswered(keys::A, true);
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.keys()[typed..],
        [(keys::A, true)],
        "the program was not given the press once the desktop answered"
    );

    let stopped = session.stop_generation();
    session.key_unanswered(keys::A, false);
    session.roundtrip_without_the_generation(&mut editor);
    assert_eq!(
        editor.keys()[typed..],
        [(keys::A, true), (keys::A, false)],
        "the release waited for the stopped generation"
    );
    assert!(
        !session.runtime.desktop_work_idle(),
        "the stopped generation was not told about the release"
    );

    drop(stopped);
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.keys()[typed..],
        [(keys::A, true), (keys::A, false)],
        "the program heard the release again once the desktop answered"
    );
}

/// `Super+W` arriving behind a queued key while the generation is stopped arms the reload
/// immediately instead of blocking behind the stopped key, waits on the loop for the owed answer
/// deadline, then swaps in the staged generation. Verifies the window identity survives, the
/// stopped process is killed, and the new generation responds.
#[test]
fn a_reload_pressed_while_the_generation_is_stopped_replaces_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    session.clock().opt_in_watchdog(GENERATION_RESPONSE);
    let (mut editor, _, id) = typing_into_a_program(&mut session);
    let candidate = session.stage_generation(Bundle {
        desktop: "stalled reload",
        applications: "",
    });
    session.select_canonical(&candidate);
    let stopped_generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();

    session.expect_generation_failures();
    let stopped = session.stop_generation();
    // Super goes to the stopped generation like any key, and W arrives
    // behind it: the permanent key cannot wait for that answer.
    session.key_unanswered(keys::LEFT_META, true);
    session.key_unanswered(keys::W, true);
    assert!(
        session.runtime.reload_pending.is_some() || session.runtime.reload_preparing.is_some(),
        "Super+W waited for the stopped generation"
    );
    session.key_unanswered(keys::W, false);
    session.key_unanswered(keys::LEFT_META, false);

    // The candidate is prepared on a thread of its own, and the prepared
    // reload then waits on the loop for the answer the stopped generation
    // owes, bounded from the moment it began to wait.
    session.turn_until("the reload to wait for the stopped generation", |session| {
        session.runtime.reload_pending.is_none()
            && session.runtime.reload_preparing.is_some()
            && session.runtime.wayland.desktop.pending_answer_deadline()
                <= Some(GENERATION_RESPONSE.deadline(IN_FLIGHT_HANDOVER_WAIT))
    });
    assert_eq!(
        session.runtime.active_generation.candidate_id, active,
        "the reload went ahead before the answer it waits for was given up on"
    );

    // Ending the generation waits for exit on closed input, so a thread must resume the SIGSTOPped
    // child once given up.
    let resumed = thread::spawn(move || {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let given_up = super::generations::await_broker_log("desktop_event_failed", &|| {
            seeddesk_test_seal::hang_guard::remaining(guard)
        });
        drop(stopped);
        given_up
    });
    session.clock().advance(IN_FLIGHT_HANDOVER_WAIT);
    session.wait_for_reload();
    assert!(
        resumed.join().expect("the stopped generation's watcher"),
        "the broker never gave up on the stopped generation"
    );

    assert_eq!(
        session.runtime.active_generation.candidate_id,
        candidate,
        "the reload was refused: {:?}",
        session.logged("desktop_reload_failed")
    );
    assert_ne!(session.generation_process_id(), stopped_generation);
    session.wait_for("the stopped generation to be ended", |_| {
        !process_exists(stopped_generation)
    });
    assert!(session.generation_failure().is_none());
    assert_eq!(session.window_id("Editor"), id);

    session.click_window(id);
    session.roundtrip(&mut editor);
    let typed = editor.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut editor);
    assert_eq!(editor.keys()[typed..], [(keys::A, true), (keys::A, false)]);
}

/// A window mapped while the generation is stopped stays undrawn instead of appearing at the
/// broker's temporary adoption rect until the desktop answers with its placement. Verifies the
/// journal records the mapping only when shown, at the final rect.
#[test]
fn a_window_drawn_while_the_generation_is_stopped_waits_for_the_desktop_to_place_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut program = session.connect_as(ProbeIdentity::new("palette", 1));
    let window = program.create_unmapped_window(&mut session, "Palette", (300, 200), None);
    let id = session.window_id("Palette");
    let mapped_records = |session: &HeadlessSession| -> Vec<serde_json::Value> {
        session
            .logged("application_mapped")
            .into_iter()
            .filter(|record| record["window"] == id)
            .collect()
    };
    let shown = |session: &HeadlessSession| {
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == id)
            .expect("the program's window")
            .presented()
    };

    let stopped = session.stop_generation();
    program.draw_without_the_generation(&mut session, window);
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the program's window");
    assert!(record.mapped, "the program's first frame was not taken");
    assert!(
        !shown(&session),
        "the window was shown before the desktop placed it"
    );
    assert_eq!(
        mapped_records(&session),
        Vec::<serde_json::Value>::new(),
        "the window's mapping was recorded before the desktop placed it"
    );

    drop(stopped);
    session.roundtrip(&mut program);
    assert!(
        shown(&session),
        "the window was not shown once the desktop placed it"
    );
    let placed = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the program's window")
        .rectangle;
    let records = mapped_records(&session);
    assert_eq!(
        records.len(),
        1,
        "the shown window's mapping was not recorded exactly once: {records:?}"
    );
    assert_eq!(
        (
            &records[0]["x"],
            &records[0]["y"],
            &records[0]["width"],
            &records[0]["height"]
        ),
        (
            &serde_json::json!(placed.x),
            &serde_json::json!(placed.y),
            &serde_json::json!(placed.width),
            &serde_json::json!(placed.height)
        ),
        "the window's mapping names a rectangle other than the one it is shown on"
    );
}

/// Guards against a race where a window maps mid-request: the stale answer keeps the broker's
/// mapped state, but its placement never saw the window drawn, so showing must wait for the next
/// answer triggered by drawing. Otherwise the window visibly jumps from its adoption rect and
/// intermediate clicks hit empty desktop.
#[test]
fn a_window_drawn_while_an_answer_is_worked_out_waits_for_the_answer_that_saw_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut program = session.connect_as(ProbeIdentity::new("palette", 1));
    let window = program.create_unmapped_window(&mut session, "Palette", (300, 200), None);
    let id = session.window_id("Palette");
    let window_state = |session: &HeadlessSession| {
        let record = session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == id)
            .expect("the program's window");
        (record.presented(), record.rectangle)
    };

    let stopped = session.stop_generation();
    session
        .runtime
        .reconcile_active_desktop_state()
        .expect("the reconciliation is queued");
    assert!(
        !session.runtime.desktop_work_idle(),
        "nothing was asked of the generation before the program drew"
    );
    program.draw_without_the_generation(&mut session, window);
    let (shown, adopted) = window_state(&session);
    assert!(!shown, "the window was shown before the desktop placed it");

    drop(stopped);
    session.roundtrip(&mut program);
    session.settle();
    let (shown, placed) = window_state(&session);
    assert!(shown, "the window was not shown once the desktop placed it");
    assert_ne!(
        placed, adopted,
        "the desktop placed the window where the broker adopted it, so this cannot tell a \
         window shown too early from one shown in time"
    );
    let records: Vec<serde_json::Value> = session
        .logged("application_mapped")
        .into_iter()
        .filter(|record| record["window"] == id)
        .collect();
    assert_eq!(
        records.len(),
        1,
        "the shown window's mapping was not recorded exactly once: {records:?}"
    );
    assert_eq!(
        (
            &records[0]["x"],
            &records[0]["y"],
            &records[0]["width"],
            &records[0]["height"]
        ),
        (
            &serde_json::json!(placed.x),
            &serde_json::json!(placed.y),
            &serde_json::json!(placed.width),
            &serde_json::json!(placed.height)
        ),
        "the window was shown where the broker adopted it, before the desktop placed it"
    );
}

/// When the user moves the pointer while an earlier generation request is in flight, the stale
/// position echoed in that answer is not treated as a placement. The pointer remains at the newer
/// hand position and the next click lands there.
#[test]
fn an_answer_never_pulls_the_pointer_back_to_where_its_request_found_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let found = crate::model::Point { x: 300.0, y: 300.0 };
    let moved = crate::model::Point { x: 700.0, y: 500.0 };
    session.move_pointer(found);

    let stopped = session.stop_generation();
    session
        .runtime
        .reconcile_active_desktop_state()
        .expect("the reconciliation is queued");
    assert!(!session.runtime.desktop_work_idle());
    session.move_pointer_unanswered(moved);

    drop(stopped);
    session.settle();
    assert_eq!(
        session.runtime.model.pointer(),
        moved,
        "the answer put the pointer back where its request found it"
    );
    assert_eq!(session.runtime.wayland.pointer_positions.input, moved);
}
