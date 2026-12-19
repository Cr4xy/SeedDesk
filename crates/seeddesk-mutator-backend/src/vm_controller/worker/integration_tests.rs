//! End-to-end worker test for a hand-granted real guest.

use super::*;
use crate::{
    vm_bridge::{
        VmDiagnosticQuery, VmGestureDirection, VmGestureKind, VmKeyAction, VmKeyboardStep,
        VmPayloadEncoding, VmPointerButton, VmPortalOutcome, VmPortalReply, VmProfile,
        VmToolRequest, VmTouchAction, VmTouchEvent,
    },
    vm_lease::VmAuthority,
};

use crate::vm_controller::display::MAX_SCREEN_PIXELS;
use crate::vm_controller::gateway::VmGateway;
use serde_json::json;
use std::{fs, path::Path, process::Command, time::Duration};

use crate::vm_controller::run_record::vm_run_paths;

#[test]
fn guest_process_keeps_archive_excluded_after_its_controller_releases_the_lease() {
    let (_temporary, store) = crate::tests_prelude::test_chat_store();
    let identity = "000000000000000000000000000000ab";
    let lease = store
        .claim_chat_process_presence(identity)
        .unwrap()
        .unwrap();
    let mut command = Command::new("/bin/sleep");
    command.arg("infinity");
    crate::inherit_chat_process_lease(&mut command, Some(&lease));
    let mut child = command.spawn().unwrap();
    drop(lease);
    let excluded = store.claim_chat_quiescence(identity);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        excluded.unwrap().is_none(),
        "the actual guest child must keep archive cleanup fenced"
    );
    // Keep a live presence fd to force the unavailable-fence retry path (mimicking a parallel fork
    // holding the fd before exec).
    let mut passing_fork = Some(
        store
            .claim_chat_process_presence(identity)
            .unwrap()
            .unwrap(),
    );
    assert!(
        store.claim_chat_quiescence(identity).unwrap().is_none(),
        "the transient holder was not observed"
    );
    drop(passing_fork.take());
    let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(3));
    assert!(
        seeddesk_wait::lock_free(&store.process_lock_path(identity), &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap(),
        "guest subprocess never released its inherited process fence"
    );
    let quiescence = store
        .claim_chat_quiescence(identity)
        .unwrap()
        .expect("the fence is free once every holder let go");
    assert!(store
        .claim_chat_process_presence(identity)
        .unwrap()
        .is_none());
    drop(quiescence);
}

/// Count differing pixels inside `region` between two saved frames.
/// Whole-frame diffs pass spuriously when the pointer bitmap or bar clock moves, so callers pass a
/// rectangle excluding both to isolate guest drawing.
#[track_caller]
fn pixels_changed(first: &Path, second: &Path, region: (u32, u32, u32, u32)) -> usize {
    let read = |path: &Path| {
        let bytes = fs::read(path).expect("a frame this test saved");
        seeddesk_core::icon::decode_png_with_max_pixels(&bytes, MAX_SCREEN_PIXELS)
            .expect("a frame the guest drew")
    };
    let (first, second) = (read(first), read(second));
    assert_eq!(
        (first.width, first.height),
        (second.width, second.height),
        "two frames of one guest are the same size"
    );
    let (left, top, right, bottom) = region;
    let mut changed = 0;
    for y in top..bottom.min(first.height) {
        for x in left..right.min(first.width) {
            let index = (y * first.width + x) as usize;
            if first.pixels[index] != second.pixels[index] {
                changed += 1;
            }
        }
    }
    changed
}

struct GuestDriver<'a> {
    gateway: &'a VmGateway,
    frames: &'a Path,
}

impl<'a> GuestDriver<'a> {
    fn save(&self, name: &str, reply: &VmPortalReply) {
        let save_image = |leaf: String, image: &str| {
            let decoded = crate::vm_bridge::decode_base64(image).unwrap();
            seeddesk_atomic_file::write(self.frames.join(leaf), &decoded).unwrap();
        };
        if let Some(image) = &reply.image_png_base64 {
            save_image(format!("{name}.png"), image);
        }
        for (index, image) in reply.images_png_base64.iter().enumerate() {
            save_image(format!("{name}-capture-{index:02}.png"), image);
        }
        for (index, image) in reply.image_sequence_png_base64.iter().enumerate() {
            save_image(format!("{name}-{index:02}.png"), image);
        }
        println!("{name}: {} — {}", reply.outcome.wire(), reply.summary);
    }

    #[track_caller]
    fn ok(&self, request: &VmToolRequest) -> VmPortalReply {
        let reply = self.gateway.answer(request);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        reply
    }

    #[track_caller]
    fn ok_and_save(&self, name: &str, request: &VmToolRequest) -> VmPortalReply {
        let reply = self.gateway.answer(request);
        self.save(name, &reply);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        reply
    }

    #[track_caller]
    fn exec_ok(&self, command: &str, root: bool, action: &str) -> VmPortalReply {
        let reply = self.gateway.answer(&VmToolRequest::Exec {
            command: command.to_owned(),
            timeout_ms: crate::vm_bridge::MAX_GUEST_COMMAND_TIMEOUT_MS,
            max_output_bytes: 16 * 1024,
            root,
        });
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{action}: {reply:?}");
        assert_eq!(reply.data["success"], json!(true), "{action}: {reply:?}");
        reply
    }

    #[track_caller]
    fn assert_input_ok(reply: &VmPortalReply, action: &str) {
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{action}: {reply:?}");
        assert_eq!(
            reply.data["input_delivery"]["transport"]["accepted"],
            json!(true),
            "QEMU did not accept every {action} transition: {reply:?}"
        );
        assert_eq!(
            reply.data["input_delivery"]["guest_observation"]["observed"],
            json!(true),
            "the guest kernel did not observe every {action} boundary: {reply:?}"
        );
    }

    #[track_caller]
    fn input_ok(&self, request: &VmToolRequest, action: &str) -> VmPortalReply {
        let reply = self.gateway.answer(request);
        Self::assert_input_ok(&reply, action);
        reply
    }

    #[track_caller]
    fn input_ok_and_save(
        &self,
        name: &str,
        request: &VmToolRequest,
        action: &str,
    ) -> VmPortalReply {
        let reply = self.gateway.answer(request);
        self.save(name, &reply);
        Self::assert_input_ok(&reply, action);
        reply
    }

    fn move_mouse_request(
        output: u32,
        x: u32,
        y: u32,
        motion: Option<(u64, u32)>,
    ) -> VmToolRequest {
        VmToolRequest::MoveMouse {
            output,
            x,
            y,
            duration_ms: motion.map(|(ms, _)| ms),
            steps: motion.map(|(_, steps)| steps),
        }
    }

    #[track_caller]
    fn move_mouse_ok(
        &self,
        output: u32,
        x: u32,
        y: u32,
        motion: Option<(u64, u32)>,
    ) -> VmPortalReply {
        self.ok(&Self::move_mouse_request(output, x, y, motion))
    }

    #[track_caller]
    fn move_mouse_ok_and_save(
        &self,
        name: &str,
        output: u32,
        x: u32,
        y: u32,
        motion: Option<(u64, u32)>,
    ) -> VmPortalReply {
        self.ok_and_save(name, &Self::move_mouse_request(output, x, y, motion))
    }

    fn wait_and_save(&self, name: &str, output: u32, wait_ms: u64) -> VmPortalReply {
        let reply = self
            .gateway
            .answer(&VmToolRequest::WaitAndSnapshot { wait_ms, output });
        self.save(name, &reply);
        reply
    }

    #[track_caller]
    fn wait_ok_and_save(&self, name: &str, output: u32, wait_ms: u64) -> VmPortalReply {
        let reply = self.wait_and_save(name, output, wait_ms);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        reply
    }

    #[track_caller]
    fn snapshot_ok_and_save(&self, name: &str, output: u32) -> VmPortalReply {
        let reply = self.gateway.answer(&VmToolRequest::Snapshot { output });
        self.save(name, &reply);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        reply
    }

    #[track_caller]
    fn changed(&self, first: &str, second: &str, region: (u32, u32, u32, u32)) -> usize {
        pixels_changed(&self.frames.join(first), &self.frames.join(second), region)
    }
}

fn touch_event(at_ms: u64, action: VmTouchAction, x: u32, y: u32) -> VmTouchEvent {
    VmTouchEvent {
        at_ms,
        action,
        contact: 0,
        x,
        y,
    }
}

fn key_step(key: &str, action: VmKeyAction, duration_ms: Option<u64>) -> VmKeyboardStep {
    VmKeyboardStep {
        key: key.to_owned(),
        action,
        duration_ms,
    }
}

/// Boot a real interactive guest and drive every bounded operation through
/// it.
///
/// This is the one check that starts QEMU directly, so it is never part of
/// the gate: a VM slot costs what it costs and no test may manufacture the
/// person's lab grant. It is run by hand on a machine with `/dev/kvm`,
/// against a checkout whose exact runtime outputs install the guest:
///
/// ```sh
/// SEEDDESK_INTERACTIVE_VM_ARTIFACTS=$PWD/target/release \
/// SEEDDESK_INTERACTIVE_VM_ROOT=$PWD \
///   ./scripts/cargo.sh test -p seeddesk-mutator --all-features \
///     -- --ignored --nocapture a_granted_full_profile_guest_answers
/// ```
///
/// Every frame it reads is written into a directory it names on the way
/// past, so a failure can be looked at rather than guessed at.
#[test]
#[ignore = "boots a real guest; run by hand after make check"]
fn a_granted_full_profile_guest_answers_every_bounded_operation() {
    let Some(artifacts) =
        std::env::var_os("SEEDDESK_INTERACTIVE_VM_ARTIFACTS").map(std::path::PathBuf::from)
    else {
        panic!("SEEDDESK_INTERACTIVE_VM_ARTIFACTS must name a release output directory");
    };
    // `SEEDDESK_INTERACTIVE_VM_ROOT` must name a main checkout (not a linked
    // worktree), because `ChatStore::open` and the repository reader require one.
    let root = std::env::var_os("SEEDDESK_INTERACTIVE_VM_ROOT")
        .map(std::path::PathBuf::from)
        .expect(
            "SEEDDESK_INTERACTIVE_VM_ROOT must name the checkout whose substrate plans the boot",
        );
    let (_, common_git_directory) = crate::resolve_canonical_repository(&root)
        .expect("SEEDDESK_INTERACTIVE_VM_ROOT must name a main checkout");
    let revision = Command::new("git")
        .current_dir(&root)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .expect("read the exact hand-run guest revision");
    assert!(
        revision.status.success(),
        "Git could not resolve the hand-run HEAD"
    );
    let revision_oid = String::from_utf8(revision.stdout)
        .expect("the hand-run revision is UTF-8")
        .trim()
        .to_owned();
    // Named rather than temporary, and not removed on the way out: a
    // failed boot retains everything the guest wrote, and a directory
    // this test deleted behind itself would take that evidence with it.
    let state = std::path::PathBuf::from("/tmp/seeddesk-interactive-vm-state");
    let _ = fs::remove_dir_all(&state);
    fs::create_dir_all(&state).unwrap();
    let frames = std::path::PathBuf::from("/tmp/seeddesk-interactive-vm-frames");
    let _ = fs::remove_dir_all(&frames);
    fs::create_dir_all(&frames).unwrap();
    let identity = "0123456789abcdef0123456789abcdef";
    let (events_sender, events) = crate::events::mpsc::channel();
    let worker = VmWorkerHandle::start(
        VmWorkerConfig {
            process_lease: std::sync::Arc::new(
                crate::ChatStore::open(&root)
                    .unwrap()
                    .claim_chat_process_presence(identity)
                    .unwrap()
                    .unwrap(),
            ),
            chat_identity: identity.to_owned(),
            chat_id: 1,
            authority: VmAuthority {
                epoch: 1,
                incarnation: 1,
            },
            nonce: "hand-run".to_owned(),
            canonical_root: root.clone(),
            common_git_directory,
            artifacts,
            workspace: root,
            revision_oid,
            accepted: false,
            profile: VmProfile::Full,
            state_directory: state.clone(),
        },
        events_sender,
    )
    .unwrap();

    let gateway = VmGateway::new();
    let mut ready = None;
    let deadline = seeddesk_test_seal::hang_guard::now() + Duration::from_secs(900);
    while seeddesk_test_seal::hang_guard::now() < deadline {
        match events.recv_timeout(Duration::from_secs(5)) {
            Ok(VmWorkerEvent::Waiting { detail, .. }) => println!("waiting: {detail}"),
            Ok(VmWorkerEvent::SlotHeld { slot, .. }) => println!("slot {slot}"),
            Ok(VmWorkerEvent::Progress { phase, detail, .. }) => {
                println!("{}: {detail}", phase.wire())
            }
            Ok(VmWorkerEvent::Ready { facts, .. }) => {
                ready = Some(facts);
                break;
            }
            Ok(VmWorkerEvent::Health { .. }) => {
                panic!("the worker reported restart health before becoming ready")
            }
            Ok(VmWorkerEvent::Failed { reason, .. }) => panic!("boot failed: {reason}"),
            Ok(VmWorkerEvent::Stopped { .. }) => panic!("the worker stopped early"),
            Err(crate::events::mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => panic!("the worker went away: {error}"),
        }
    }
    let facts = ready.expect("the guest became ready");
    println!(
        "ready: slot {} {}x{} applications {:?}",
        facts.slot, facts.width, facts.height, facts.applications
    );
    gateway.publish(
        Some((
            VmAuthority {
                epoch: 1,
                incarnation: 1,
            },
            worker.jobs(),
        )),
        None,
        None,
        json!({"phase": "ready"}),
    );

    let driver = GuestDriver {
        gateway: &gateway,
        frames: &frames,
    };

    let status = driver.ok(&VmToolRequest::Status);
    assert!(facts.touchscreen && facts.touchpad && facts.guest_output_audio);
    assert!(!facts.stylus);

    let sequence = driver.ok(&VmToolRequest::CaptureFrames {
        duration_ms: 500,
        fps: 4,
        output: 0,
    });
    assert_eq!(sequence.images_png_base64.len(), 2);
    assert_eq!(sequence.data["source"], "recorded_display_frames");
    let audio = driver.ok(&VmToolRequest::CaptureAudio { duration_ms: 250 });
    assert!(audio.audio_wav_base64.is_some());

    let direct_touch = driver.ok(&VmToolRequest::Touch {
        events: vec![
            touch_event(0, VmTouchAction::Begin, facts.width / 2, facts.height / 2),
            touch_event(
                50,
                VmTouchAction::Move,
                facts.width / 2 + 10,
                facts.height / 2,
            ),
            touch_event(
                100,
                VmTouchAction::End,
                facts.width / 2 + 10,
                facts.height / 2,
            ),
        ],
    });
    assert_eq!(direct_touch.data["contacts_released"], true);
    let gesture = driver.ok(&VmToolRequest::TouchpadGesture {
        kind: VmGestureKind::Swipe,
        direction: VmGestureDirection::Left,
        amount: 3,
        duration_ms: 300,
        steps: 12,
        fingers: 3,
    });
    assert_eq!(gesture.data["contacts_released"], true);
    assert_eq!(facts.outputs, vec![0, 1]);
    assert_eq!(
        status.data["pointer_spaces"].as_array().map(Vec::len),
        Some(2)
    );
    let secondary = driver.snapshot_ok_and_save("secondary-ready", 1);
    assert_eq!(secondary.data["pointer_space"]["output"], json!(1));

    let session_probe = format!(
        "test \"$(cat /sys/class/tty/tty0/active)\" = tty{} && \
         for id in $(/usr/bin/loginctl list-sessions --no-legend --no-pager | awk '{{print $1}}'); \
         do test \"$(/usr/bin/loginctl show-session \"$id\" --property=VTNr --value)\" = {} && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Active --value)\" = yes && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=State --value)\" = active && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Desktop --value)\" = SeedDesk && exit 0; \
         done; exit 1",
        seeddesk_core::system::VT_NUMBER,
        seeddesk_core::system::VT_NUMBER,
    );

    driver.exec_ok(
        "printf '%s\\n' preserved > /home/seedtest/seeddesk-overlay-marker", // atomic-write: exempt read by later exec calls after this one returned
        false,
        "plant an overlay marker",
    );
    let boot_before_seeddesk_restart = driver
        .exec_ok(
            "cat /proc/sys/kernel/random/boot_id",
            false,
            "read the guest boot identity before restarting only SeedDesk",
        )
        .data["stdout"]
        .as_str()
        .expect("the guest reported its boot identity")
        .trim()
        .to_owned();

    let seeddesk_restart = driver.ok(&VmToolRequest::RestartSeedDesk { log_filter: None });
    assert!(seeddesk_restart.data["old_process"].is_object());
    assert!(seeddesk_restart.data["new_process"].is_object());
    assert_ne!(
        seeddesk_restart.data["old_process"], seeddesk_restart.data["new_process"],
        "an in-place restart must replace the exact broker process identity"
    );
    assert_eq!(
        seeddesk_restart.data["boot_id"],
        json!(boot_before_seeddesk_restart),
        "restarting only SeedDesk must not replace the guest operating system"
    );
    driver.exec_ok(
        &session_probe,
        false,
        "prove the restarted SeedDesk VT session",
    );

    let guest_restart = driver.ok(&VmToolRequest::RestartGuest);
    assert!(guest_restart.data["old_boot_id"].is_string());
    assert!(guest_restart.data["new_boot_id"].is_string());
    assert_ne!(
        guest_restart.data["old_boot_id"], guest_restart.data["new_boot_id"],
        "vm_restart_guest must observe a genuinely new kernel boot"
    );
    driver.exec_ok(
        "test \"$(cat /home/seedtest/seeddesk-overlay-marker)\" = preserved",
        false,
        "read the marker from the retained overlay",
    );
    driver.exec_ok(
        &session_probe,
        false,
        "prove the rebooted SeedDesk VT session",
    );

    driver.exec_ok(
        "test ! -e /opt/seeddesk/seeddeskctl.lifecycle-test && \
         mv /opt/seeddesk/seeddeskctl /opt/seeddesk/seeddeskctl.lifecycle-test",
        true,
        "make the candidate's next startup fail after its trusted stop",
    );
    let failed_restart = gateway.answer(&VmToolRequest::RestartSeedDesk { log_filter: None });
    assert_eq!(
        failed_restart.outcome,
        VmPortalOutcome::Failed,
        "removing the candidate launch path must fail its restart: {failed_restart:?}"
    );
    assert_eq!(failed_restart.data["desktop"], json!("failed"));
    assert!(failed_restart.data["old_process"].is_object());
    assert!(
        failed_restart.data["new_process"].is_null(),
        "the induced launch failure must occur after the trusted stop ended the old broker"
    );
    driver.exec_ok(
        "printf reachable",
        false,
        "reach the guest after the candidate startup failure",
    );
    let diagnostics = gateway.answer(&VmToolRequest::Diagnostics {
        kind: crate::vm_bridge::VmDiagnosticKind::Processes,
        max_bytes: 16 * 1024,
        query: VmDiagnosticQuery::default(),
    });
    assert_eq!(
        diagnostics.outcome,
        VmPortalOutcome::Ok,
        "diagnostics remain reachable after candidate failure: {diagnostics:?}"
    );
    driver.exec_ok(
        "mv /opt/seeddesk/seeddeskctl.lifecycle-test /opt/seeddesk/seeddeskctl",
        true,
        "restore the candidate controller",
    );
    driver.ok(&VmToolRequest::RestartGuest);

    let application = facts
        .applications
        .iter()
        .find(|identifier| *identifier != "mutator")
        .cloned()
        .expect("a guest with something to launch");

    driver.input_ok_and_save(
        "launched",
        &VmToolRequest::LaunchApp {
            application_id: application.clone(),
        },
        "application-launch keyboard route",
    );
    driver.wait_ok_and_save("after-launch", 1, 2_000);

    // Hover output 1's Menu control without clicking: hovering changes pixels beside the pointer,
    // proving motion reached that output rather than only updating controller bookkeeping.
    let bar_y = facts.height - 17;
    driver.move_mouse_ok(1, facts.width / 2, facts.height / 2, None);
    driver.wait_and_save("hover-before", 1, 800);

    driver.ok(&VmToolRequest::StartScreenRecording {
        duration_ms: 1_500,
        frames_per_second: 10,
        output: 1,
    });
    let onto = driver.move_mouse_ok_and_save("hover-move", 1, 48, bar_y, Some((400, 12)));
    assert_eq!(onto.data["pointer"]["x"], json!(48));
    assert_eq!(onto.data["pointer"]["y"], json!(bar_y));
    assert_eq!(onto.data["pointer"]["output"], json!(1));
    assert_eq!(onto.data["moved"]["buttons_pressed"], json!(false));
    let recording = driver.ok_and_save("hover-recording", &VmToolRequest::FinishScreenRecording);
    assert_eq!(recording.image_sequence_png_base64.len(), 16);
    driver.wait_and_save("hover-after", 1, 800);

    driver.move_mouse_ok(1, facts.width / 2, facts.height / 2, Some((400, 12)));
    driver.wait_and_save("hover-left", 1, 1_200);

    // The chip the pointer went to, read only where the pointer cannot
    // have drawn: the columns to its left. The bar's clock sits at the
    // far right of the same rows, so it cannot be what passes this.
    let chip = (0, facts.height - 34, 48 - CURSOR_EDGE, facts.height);
    let lit = driver.changed("hover-before.png", "hover-after.png", chip);
    let given_back = driver.changed("hover-after.png", "hover-left.png", chip);
    let residue = driver.changed("hover-before.png", "hover-left.png", chip);
    println!("hover: lit {lit}, given back {given_back}, residue {residue}");
    assert!(
        lit >= REACTED_PIXELS,
        "moving onto a bar control without pressing anything changed only \
         {lit} pixels of it: hovering did not reach the guest"
    );
    assert!(
        given_back >= REACTED_PIXELS,
        "moving away from the control changed only {given_back} pixels of \
         it: what hovering lit up never went out"
    );
    assert!(
        residue < lit,
        "the control is further from how it started ({residue} pixels) \
         after being hovered and left than hovering itself changed ({lit})"
    );

    driver.input_ok_and_save(
        "clicked",
        &VmToolRequest::Click {
            output: Some(1),
            x: Some(48),
            y: Some(bar_y),
            button: VmPointerButton::Left,
            count: 1,
        },
        "click",
    );
    driver.wait_and_save("menu-open", 1, 1_200);
    let above_the_bar = (0, 0, facts.width, facts.height - 34);
    let click_changed = driver.changed("hover-left.png", "menu-open.png", above_the_bar);
    assert!(
        click_changed >= REACTED_PIXELS,
        "clicking output 1's Menu control changed only {click_changed} pixels above its bar"
    );

    // Put the pointer in the menu's program list before taking the
    // baseline. A coordinate-bearing scroll to that same output-local
    // pixel then changes only the list, not the cursor position.
    let list_x = 350;
    let list_y = facts.height / 2;
    driver.move_mouse_ok(1, list_x, list_y, Some((200, 8)));
    driver.wait_and_save("scroll-before", 1, 400);
    let scrolled = driver.input_ok(
        &VmToolRequest::Scroll {
            output: Some(1),
            x: Some(list_x),
            y: Some(list_y),
            horizontal: 0,
            vertical: 3,
        },
        "wheel action",
    );
    assert_eq!(scrolled.data["scrolled"]["vertical"], json!(3));
    assert_eq!(scrolled.data["pointer"]["output"], json!(1));
    driver.wait_and_save("scroll-after", 1, 500);
    let scroll_changed = driver.changed("scroll-before.png", "scroll-after.png", above_the_bar);
    assert!(
        scroll_changed >= REACTED_PIXELS,
        "scrolling output 1's open program list changed only {scroll_changed} pixels"
    );

    driver.input_ok(
        &VmToolRequest::TypeText {
            text: "note".to_owned(),
        },
        "typed key",
    );
    driver.wait_and_save("menu-typed", 1, 800);
    // Everything above the bar: the pointer has not moved since the menu
    // opened, and the clock is not up there.
    let typing_changed = driver.changed("scroll-after.png", "menu-typed.png", above_the_bar);
    println!("typing changed {typing_changed} pixels");
    assert!(
        typing_changed >= REACTED_PIXELS,
        "typing changed only {typing_changed} pixels of the guest's screen"
    );

    // Menu geometry: 560px height, 34px bar, 10px inset, 32px search field.
    let search_y = facts.height - 34 - 560 + 10 + 16;
    driver.move_mouse_ok(1, 90, search_y, Some((200, 8)));
    let held = driver.input_ok(
        &VmToolRequest::PointerButton {
            button: VmPointerButton::Left,
            pressed: true,
        },
        "held pointer-button press",
    );
    assert_eq!(held.data["pointer"]["held_buttons"], json!(["left"]));
    driver.wait_and_save("drag-selection-before", 1, 250);
    let dragged_within = driver.move_mouse_ok(1, 40, search_y, Some((300, 12)));
    assert_eq!(dragged_within.data["moved"]["buttons_pressed"], json!(true));
    assert_eq!(
        dragged_within.data["moved"]["held_buttons"],
        json!(["left"])
    );
    driver.wait_ok_and_save("drag-selection-after", 1, 300);
    let within_changed = driver.changed(
        "drag-selection-before.png",
        "drag-selection-after.png",
        (60, search_y - 9, 82, search_y + 9),
    );
    assert!(
        within_changed >= REACTED_PIXELS,
        "a held text-selection drag within output 1 changed only {within_changed} pixels between the cursor endpoints"
    );
    driver.snapshot_ok_and_save("drag-cross-before", 0);
    let dragged_across =
        driver.move_mouse_ok(0, facts.width / 2, facts.height / 2, Some((500, 20)));
    assert_eq!(dragged_across.data["pointer"]["output"], json!(0));
    assert_eq!(
        dragged_across.data["pointer"]["held_buttons"],
        json!(["left"])
    );
    driver.wait_ok_and_save("drag-cross-after", 0, 300);
    let across_changed = driver.changed(
        "drag-cross-before.png",
        "drag-cross-after.png",
        (
            facts.width / 2,
            facts.height / 2,
            facts.width / 2 + CURSOR_EDGE,
            facts.height / 2 + CURSOR_EDGE,
        ),
    );
    assert!(
        across_changed >= REACTED_PIXELS,
        "crossing onto output 0 while held changed only {across_changed} pixels where its cursor arrived"
    );
    let released = driver.input_ok(
        &VmToolRequest::PointerButton {
            button: VmPointerButton::Left,
            pressed: false,
        },
        "held pointer-button release",
    );
    assert_eq!(released.data["pointer"]["held_buttons"], json!([]));

    driver.input_ok(
        &VmToolRequest::PressKey {
            key: "escape".to_owned(),
            times: 1,
        },
        "named key press",
    );
    driver.wait_and_save("menu-closed", 1, 800);

    driver.move_mouse_ok(1, facts.width / 2, facts.height / 2, Some((300, 12)));
    let outside = gateway.answer(&VmToolRequest::MoveMouse {
        output: 1,
        x: facts.width,
        y: facts.height / 2,
        duration_ms: None,
        steps: None,
    });
    assert_eq!(outside.outcome, VmPortalOutcome::Refused, "{outside:?}");
    assert_eq!(outside.data["pointer"]["output"], json!(1));

    let sequence = driver.input_ok(
        &VmToolRequest::KeyboardSequence {
            steps: vec![
                key_step("shift", VmKeyAction::Down, None),
                key_step("a", VmKeyAction::Press, Some(30)),
                key_step("shift", VmKeyAction::Up, None),
                key_step("backspace", VmKeyAction::Repeat, Some(150)),
            ],
        },
        "keyboard sequence",
    );
    assert_eq!(sequence.data["held_keys"], json!([]));
    driver.input_ok(
        &VmToolRequest::KeyChord {
            keys: vec!["ctrl".to_owned(), "alt".to_owned(), "shift".to_owned()],
        },
        "simultaneous key chord",
    );

    driver.ok(&VmToolRequest::FixtureUpload {
        path: "hand-run/binary.bin".to_owned(),
        data_base64: "AP+A".to_owned(),
        input_encoding: VmPayloadEncoding::Base64,
    });
    let fixture = driver.ok(&VmToolRequest::FixtureDownload {
        path: "hand-run/binary.bin".to_owned(),
        max_bytes: 16,
    });
    assert_eq!(fixture.data["data_base64"], json!("AP+A"));
    assert_eq!(fixture.data["encoding"], json!("binary"));

    driver.ok(&VmToolRequest::ClipboardWrite {
        mime_type: "text/plain;charset=utf-8".to_owned(),
        data_base64: "aGFuZC1ydW4tY2xpcGJvYXJk".to_owned(),
        input_encoding: VmPayloadEncoding::Utf8,
    });
    let clipboard = driver.ok(&VmToolRequest::ClipboardRead {
        mime_types: vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/plain".to_owned(),
        ],
        max_bytes: 1_024,
    });
    assert_eq!(
        clipboard.data["data_base64"],
        json!("aGFuZC1ydW4tY2xpcGJvYXJk")
    );

    let measured = gateway.answer(&VmToolRequest::MeasureFps {
        application_id: Some(application.clone()),
        duration_ms: 3_000,
    });
    println!(
        "fps: {}",
        serde_json::to_string_pretty(&measured.data).unwrap()
    );
    assert_eq!(measured.outcome, VmPortalOutcome::Ok, "{measured:?}");
    assert!(measured.data["sample_duration_ms"].as_u64().unwrap_or(0) >= 1_000);
    assert!(measured.data["presented"]["page_flips"].is_number());
    assert!(measured.data["committed"]["surface_commits"].is_number());

    driver.ok(&VmToolRequest::CloseApp {
        application_id: application,
    });

    // The person takes it away. The slot is free only once QEMU is gone.
    let record = vm_run_paths(&state, identity).record;
    assert!(record.is_file(), "a running guest leaves a durable record");
    gateway.publish(
        None,
        None,
        Some((VmPortalOutcome::Revoked, "taken away".to_owned())),
        json!({"phase": "off"}),
    );
    let mut worker = worker;
    worker.join();
    let stopped = events
        .recv_timeout(Duration::from_secs(120))
        .expect("the worker reports what became of its guest");
    assert!(
        matches!(stopped, VmWorkerEvent::Stopped { .. }),
        "{stopped:?}"
    );
    assert!(!record.exists(), "a reaped guest leaves no record behind");
    assert!(
        gateway
            .answer(&VmToolRequest::Snapshot { output: 0 })
            .outcome
            == VmPortalOutcome::Revoked,
        "nothing reaches a guest that was taken away"
    );
    println!("frames are in {}", frames.display());
}

/// How far from a pointer's position its own drawing can still reach.
/// Anything beyond this is the guest's, whatever the cursor theme is.
const CURSOR_EDGE: u32 = 24;

/// What counts as a control reacting rather than a stray pixel. A chip
/// lighting up under the pointer is measured in the hundreds.
const REACTED_PIXELS: usize = 64;
