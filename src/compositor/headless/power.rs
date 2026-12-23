//! Laptop power across the broker, the generation and logind, end to end on a
//! headless session with the machine's power services stood in for
//! ([`HeadlessStart::power_services`], `power_services.rs`).
//!
//! This is what the desktop VM layer's `power` case asserted with its Python
//! logind/UPower oracle and a fake backlight tree in the guest, less what
//! needs a real machine: the broker holds logind's sleep delay; an external
//! sleep has the session protected — the lock curtain, no window with the
//! keyboard, the displays off — before the broker lets the delay go, and the
//! resume renews the delay and swallows the wake gesture; a hardware
//! brightness key and the Power page each reach the panel; a suspend logind
//! refuses keeps the lock and every program; a generation stalled in an
//! exchange yields to the protection, and the same desktop is restored in a
//! new generation process; and idle blanks, then powers off, the displays,
//! with typing during display wake reaching the password field immediately.
//!
//! Software GLES also renders the client, idle blank and resumed curtain from
//! the production scene. The VM retains real KMS clearing and the installed
//! PipeWire consumer's positive delivery, closure and unsignalled exit; a
//! virtual display cannot establish either hardware boundary.

use super::power_services::{PowerServices, PANEL, PANEL_MAX};
use super::probe::*;
use super::reload_services::{approve_only_monitor, begin_stream, policy_answer, policy_call};
use super::*;
use crate::desktop_protocol::{
    BrightnessKind, DisplayPower, PowerOperation, PowerOutcome, PowerProfile, PowerResult,
    PowerState, SleepMode,
};
use serde_json::json;

#[path = "power_disturbance.rs"]
mod disturbance;

/// Linux's `KEY_BRIGHTNESSUP`.
const BRIGHTNESS_UP: u32 = 225;
const MICROSECOND: Duration = Duration::from_micros(1);
/// How long after a resume the broker takes every input as the wake
/// gesture's (`hardware/power.rs`).
const WAKE_QUARANTINE: Duration = Duration::from_millis(500);
/// How long the Power page's controls stand still before they take a press.
const CONTROLS_SETTLE: Duration = Duration::from_millis(500);
const PROGRAM_COLOR: [u8; 4] = [183, 31, 49, 255];
const CURTAIN_COLOR: [u8; 4] = [13, 13, 13, 255];

fn patch_has_color(
    frame: &super::software_rendering::SoftwareFrame,
    patch: Rect,
    color: [u8; 4],
) -> bool {
    (patch.y..patch.bottom())
        .all(|y| (patch.x..patch.right()).all(|x| frame.pixel(x as u32, y as u32) == color))
}

fn paint_program(session: &mut HeadlessSession, program: &mut Probe, window: usize) -> Rect {
    program.draw_solid(session, window, PROGRAM_COLOR);
    let content = session.client_rectangle(session.window_id("Program"));
    let frame = session.render_output("Virtual-1");
    let patch = Rect {
        x: content.x + 20,
        y: content.y + 20,
        width: 8,
        height: 8,
    };
    assert!(patch_has_color(&frame, patch, PROGRAM_COLOR));
    assert!(
        !patch_has_color(&frame, patch, CURTAIN_COLOR),
        "the curtain check must reject the real pre-sleep client pixels"
    );
    patch
}

fn start() -> HeadlessSession {
    start_from(HeadlessStart::default_display())
}

fn start_from(start: HeadlessStart) -> HeadlessSession {
    let mut session = HeadlessSession::start_with(start.power_services().capture_logs());
    session.wait_for(
        "the broker to read the machine's power services",
        |session| answered(&session.runtime.wayland.desktop_power),
    );
    session
}

/// Wait for the async lid-ownership reply too so it cannot restart the Power page settle timer
/// later.
fn answered(power: &PowerState) -> bool {
    power.connected
        && power.sleep_delay
        && power.suspend_available
        && power.battery_percent.is_some()
        && power.lid_owned
        && !power.backlights.is_empty()
}

impl HeadlessSession {
    fn services(&self) -> &PowerServices {
        self.power_services
            .as_ref()
            .expect("the session was started with power services")
    }

    /// Waits for the power-service thread alone, without turning the broker's
    /// loop: what the thread has seen that the broker has not yet answered.
    fn wait_for_the_power_thread(&self, what: &str, done: impl Fn(&PowerState) -> bool) {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        // Subscribed before the first look, so a publication between the
        // look and the wait still wakes it.
        let published = self.runtime.power.service_publications();
        while !done(&self.runtime.power.service_state()) {
            assert!(
                seeddesk_wait::ready(&*published, seeddesk_wait::Interest::Readable, &|| {
                    seeddesk_test_seal::hang_guard::remaining(guard)
                })
                .unwrap(),
                "the power-service thread never reached {what}"
            );
            published.clear().unwrap();
        }
    }

    fn power(&self) -> &PowerState {
        &self.runtime.wayland.desktop_power
    }
}

/// Wait for the submitted operation to finish, then assert its result and
/// side effects independently. Waiting for the expected value itself would
/// turn a completed but wrong operation into a fixture timeout.
fn power_reply(session: &mut HeadlessSession, before: Option<PowerResult>) -> PowerResult {
    session.wait_for(
        "the power service to finish the submitted operation",
        |session| session.power().last_result.is_some() && session.power().last_result != before,
    );
    session.power().last_result.expect("the observed reply")
}

fn power_button(session: &mut HeadlessSession, label: &str) -> WidgetInventoryNode {
    session
        .inventory()
        .one(label, |node| node.role == "button" && node.label == label)
        .1
        .clone()
}

fn settle_power_controls(session: &mut HeadlessSession) {
    // These independent fixture workers can still publish their initial
    // capabilities after the sleep observer's first answer. Complete those
    // observations before measuring the UI's stable-capability guard.
    session.wait_for("the complete power-control fixture inventory", |session| {
        session.power().hibernate_available
            && session.power().suspend_then_hibernate_available
            && session.power().power_profiles.is_some()
            && session
                .power()
                .brightness_controls
                .iter()
                .any(|control| control.kind == BrightnessKind::Keyboard)
    });
    // The first shared wake establishes the new controls' time baseline;
    // the next complete interval proves they have stood still long enough.
    session.advance_through_wakes(CONTROLS_SETTLE);
    session.advance_through_wakes(CONTROLS_SETTLE + MICROSECOND);
}

fn open_power_subpage(session: &mut HeadlessSession, label: &str) {
    let opener = super::display_confirmation::opener(session);
    session.click(centre(&opener));
    let tab = power_button(session, "Power");
    session.click(centre(&tab));
    settle_power_controls(session);
    let page = power_button(session, label);
    assert!(page.interaction.enabled);
    session.click(centre(&page));
}

#[test]
fn profile_settings_select_once_and_external_changes_survive_generation_restore() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    session.wait_for("the authenticated profile inventory", |session| {
        session.power().power_profiles.is_some()
    });
    assert_eq!(
        session.power().power_profiles.as_ref().unwrap().active,
        PowerProfile::Balanced
    );
    open_power_subpage(&mut session, "Power profiles");
    settle_power_controls(&mut session);
    let page = session.inventory();
    let saver = page
        .one("the advertised saver profile", |node| {
            node.role == "button" && node.label.to_ascii_lowercase().contains("saver")
        })
        .1
        .clone();
    assert!(saver.interaction.enabled);
    let before = session.power().last_result;
    session.click(centre(&saver));
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    session.wait_for("profile selection readback", |session| {
        session
            .power()
            .power_profiles
            .as_ref()
            .is_some_and(|profiles| profiles.active == PowerProfile::PowerSaver)
    });
    assert_eq!(
        session.services().profile_choices(),
        [PowerProfile::PowerSaver]
    );
    session.services().change_profile(PowerProfile::Balanced);
    session.wait_for("the other desktop's profile change", |session| {
        session
            .power()
            .power_profiles
            .as_ref()
            .is_some_and(|profiles| profiles.active == PowerProfile::Balanced)
    });
    let generation = session.generation_process_id();
    session.reload_canonical_generation("power-profile-restored", "");
    assert_ne!(session.generation_process_id(), generation);
    session.advance_through_wakes(Duration::from_secs(6));
    assert_eq!(
        session.power().power_profiles.as_ref().unwrap().active,
        PowerProfile::Balanced
    );
    assert_eq!(
        session.services().profile_choices(),
        [PowerProfile::PowerSaver],
        "restore replayed a manual choice"
    );
}

/// Settings' Power & Battery page over its real service relay: a kept choice is in the settings
/// file once the desktop says it has settled, a hardware choice reaches the machine, and what was
/// kept survives a reload of the desktop. Another program is refused.
#[test]
fn the_power_page_in_settings_reaches_the_store_and_the_hardware() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(
        HeadlessStart::default_display()
            .application(launches::StandIn::seedterm())
            .application(launches::StandIn::settings())
            .broker_effective_uid(unsafe { libc::geteuid() }),
    );
    session.wait_for("the complete power inventory", |session| {
        session.power().power_profiles.is_some()
            && session
                .power()
                .brightness_controls
                .iter()
                .any(|control| control.kind == BrightnessKind::Keyboard)
    });
    let terminal = super::private_bus::launch_terminal(&mut session);
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    let entry = session.start_menu_entry("Settings");
    session.click(entry);
    let settings = session
        .launches()
        .iter()
        .filter_map(launches::HeadlessLaunch::started)
        .find(|launch| launch.application_id == "settings")
        .expect("the menu launched Settings")
        .clone();
    let query = json!({"service": "power_settings", "version": 1, "operation": "query"});
    let set = |change: serde_json::Value| json!({"service": "power_settings", "version": 1, "operation": "set", "change": change});

    let answer: serde_json::Value = session.ask_desktop_service(&settings, &query);
    assert_eq!(answer["battery"]["status"], "discharging", "{answer}");
    assert_eq!(answer["battery"]["percent"], 75);
    assert_eq!(answer["profiles"]["active"], "balanced");
    let panel = answer["backlights"]["selected"].clone();
    let keyboard = answer["lights"][0].clone();
    assert_eq!(keyboard["kind"], "keyboard");

    let refused: serde_json::Value = session.ask_desktop_service(
        &terminal,
        &set(json!({"setting": "lock_after", "seconds": 60})),
    );
    assert_eq!(refused["result"], "refused");

    for change in [
        json!({"setting": "lock_after", "seconds": 1800}),
        json!({"setting": "idle", "supply": "battery", "step": "blank", "seconds": 60}),
        json!({"setting": "lid", "place": "ac", "action": "lock"}),
        json!({"setting": "power_profile", "profile": "power_saver"}),
        json!({"setting": "panel_brightness", "device": panel, "percent": 20}),
        json!({"setting": "device_brightness", "device": keyboard["id"], "level": 2}),
    ] {
        let answer: serde_json::Value = session.ask_desktop_service(&settings, &set(change));
        assert_eq!(answer["result"], "power_settings", "{answer}");
        assert_eq!(answer["settling"], true);
        let mut settled = answer;
        session.wait_for("the change to be carried out and saved", |session| {
            settled = session.ask_desktop_service(&settings, &query);
            settled["settling"] == false
        });
        assert_eq!(settled["problems"], json!([]));
    }
    let stored = session.stored().expect("the settings file");
    for (place, value) in [
        ("/generation/lock_after_seconds", json!(1800)),
        ("/generation/power/blank_battery_seconds", json!(60)),
        ("/generation/power/lid_ac", json!("lock")),
    ] {
        assert_eq!(stored.pointer(place), Some(&value), "{place}");
    }
    assert_eq!(
        session.services().profile_choices(),
        [PowerProfile::PowerSaver]
    );
    assert_eq!(session.services().keyboard_brightness(), 2);
    assert_eq!(session.services().brightness(), (PANEL_MAX / 5).to_string());

    session.reload_canonical_generation("power-page-restored", "");
    let answer: serde_json::Value = session.ask_desktop_service(&settings, &query);
    assert_eq!(answer["lock"]["after_seconds"], 1800);
    assert_eq!(answer["idle"]["battery"]["blank"], 60);
    assert_eq!(answer["lid"]["ac"], "lock");
}

#[test]
fn keyboard_settings_reach_native_off_and_firmware_keys_only_refresh() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    session.wait_for("the native keyboard-light inventory", |session| {
        session
            .power()
            .brightness_controls
            .iter()
            .any(|control| control.kind == BrightnessKind::Keyboard && control.maximum == 2)
    });
    let before = session.power().last_result;
    open_power_subpage(&mut session, "Keyboard lighting");
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    settle_power_controls(&mut session);
    let less = power_button(&mut session, "Brightness less");
    assert!(less.interaction.enabled);
    let before = session.power().last_result;
    session.click(centre(&less));
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    assert_eq!(session.services().keyboard_brightness(), 0);
    assert_eq!(
        session.services().brightness_requests(),
        [("leds".to_owned(), "input1::kbd_backlight".to_owned(), 0)],
        "the keyboard light was not set by logind for the login"
    );
    assert_eq!(
        session.power().backlights[0].percent,
        50,
        "keyboard Off changed the panel"
    );
    session.services().change_keyboard_brightness(2);
    let before = session.power().last_result;
    session.tap(230); // KEY_KBDILLUMUP: firmware already performed this adjustment.
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    assert_eq!(session.services().keyboard_brightness(), 2);
    session.wait_for("firmware brightness readback", |session| {
        session
            .power()
            .brightness_controls
            .iter()
            .any(|control| control.kind == BrightnessKind::Keyboard && control.level == 2)
    });
}

fn locked(session: &HeadlessSession) -> bool {
    session.locked()
}

fn held_delay(session: &HeadlessSession) -> u64 {
    let held = session
        .services()
        .sleep_delays()
        .into_iter()
        .filter(|(_, held)| *held)
        .map(|(serial, _)| serial)
        .collect::<Vec<_>>();
    assert_eq!(
        held.len(),
        1,
        "the broker does not hold exactly one sleep delay: {:?}",
        session.services().sleep_delays()
    );
    held[0]
}

fn delay_held(session: &HeadlessSession, serial: u64) -> bool {
    session
        .services()
        .sleep_delays()
        .into_iter()
        .find(|(delay, _)| *delay == serial)
        .unwrap_or_else(|| panic!("the broker never took sleep delay {serial}"))
        .1
}

/// The sleep boundaries the broker logged, as `(preparing, resumed, secured)`.
fn boundaries(session: &HeadlessSession) -> Vec<(bool, bool, bool)> {
    session
        .logged("power_sleep_boundary")
        .iter()
        .map(|record| {
            (
                record["preparing"] == true,
                record["resumed"] == true,
                record["secured"] == true,
            )
        })
        .collect()
}

fn program(session: &mut HeadlessSession) -> (Probe, usize, u64) {
    let (mut program, window) = session.open_window("Program", (640, 480));
    let id = session.click_window_titled("Program");
    session.roundtrip(&mut program);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(id),
        "the program's window did not take the keyboard"
    );
    session.tap(keys::A);
    session.roundtrip(&mut program);
    assert_eq!(program.keys(), [(keys::A, true), (keys::A, false)]);
    (program, window, id)
}

fn still_mapped(session: &HeadlessSession, window: u64) -> bool {
    session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == window && record.mapped)
}

fn unlock(session: &mut HeadlessSession) -> bool {
    let rejected = session.runtime.authentication.password().rejections;
    session.type_text(HEADLESS_PASSPHRASE);
    session.tap(keys::ENTER);
    session.wait_for("the lock screen to answer its passphrase", |session| {
        !locked(session) || session.runtime.authentication.password().rejections > rejected
    });
    !locked(session)
}

/// Power thread handles logind's PrepareForSleep before the broker loop turns and holds the delay
/// until curtain, focus loss, display-off, and secured boundary finish.
/// Resume takes a new delay, keeps the curtain and window, and consumes only the first key as the
/// wake gesture before unlocking.
#[test]
fn an_external_sleep_is_protected_before_logind_may_sleep_and_its_wake_gesture_reaches_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.enable_software_rendering();
    let (mut program, window, id) = program(&mut session);
    let protected_patch = paint_program(&mut session, &mut program, window);
    let program_commit = session.window_buffer_commit(id).unwrap();
    let unfinished_frame = session.submit_render("Virtual-1");
    let before_sleep = session.clock().elapsed();
    let generation = session.generation_process_id();
    let delay = held_delay(&session);
    program.forget_events(&mut session);

    session.services().prepare_for_sleep(true);
    session.wait_for_the_power_thread("the sleep preparation", |power| power.preparing);
    assert!(
        delay_held(&session, delay),
        "logind's delay was let go before the broker protected the session"
    );
    assert!(boundaries(&session).is_empty());

    // Hold hardware clear unfinished across a power-monitor cycle to catch early-ack delay leaks.
    let checkpoint = session.runtime.power.service_checkpoint();
    let watch = session.services().watch();
    let delay_at_clear = Arc::new(Mutex::new(None));
    let observed = Arc::clone(&delay_at_clear);
    session.harness().on_next_output_clear(move |state| {
        checkpoint.wait();
        *observed.lock().unwrap() = Some((
            watch.delay_held(delay),
            state.desktop_appearance.scene_plane,
            state.keyboard.current_focus().is_none(),
        ));
    });
    // This scenario protects an idle generation. Take the published power
    // transition before loop dispatch can hand it a background reply: an
    // in-flight exchange is deliberately interrupted and replaced instead.
    assert!(session.runtime.desktop_work_idle());
    session.runtime.poll_power();
    session.settle();
    assert_eq!(
        *delay_at_clear.lock().unwrap(),
        Some((Some(true), ScenePlane::Exclusive, true)),
        "the unfinished output clear must still hold logind's delay, with the curtain and no focus"
    );
    assert_eq!(boundaries(&session), [(true, false, true)]);
    assert!(locked(&session), "the lock curtain is not up");
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert_eq!(session.power().display_power, DisplayPower::Off);
    assert!(
        session.try_complete_render(unfinished_frame).is_err(),
        "a pre-sleep client frame survived display-off"
    );
    assert!(session.completed_render("Virtual-1").is_none());
    session.roundtrip(&mut program);
    assert!(
        program.has_keyboard_leave(window),
        "the program was not told it lost the keyboard: {:?}",
        program.state.events
    );
    session.wait_for("the broker to let logind's delay go", |session| {
        !delay_held(session, delay)
    });

    session.services().prepare_for_sleep(false);
    session.wait_for_the_power_thread("the resume publication", |power| power.resume_serial == 1);
    // Background replies can arrive after settle returned. They must not
    // start an exchange ahead of this scenario's resume.
    assert!(session.runtime.desktop_work_idle());
    session.runtime.poll_power();
    session.wait_for("the resume", |session| {
        session.power().resume_serial == 1 && session.power().display_power == DisplayPower::On
    });
    assert_eq!(
        boundaries(&session),
        [(true, false, true), (false, true, true)]
    );
    session.wait_for("a new sleep delay", |session| {
        session
            .services()
            .sleep_delays()
            .iter()
            .any(|(serial, held)| *serial > delay && *held)
    });
    assert!(locked(&session), "the resume took the lock curtain down");
    assert!(session.broker_running());
    assert_eq!(
        session.generation_process_id(),
        generation,
        "sleep and resume replaced the settled generation\n{}",
        session.captured_logs()
    );
    assert!(still_mapped(&session, id), "the program's window went away");
    let curtain = session.render_output("Virtual-1");
    assert_eq!(curtain.pixel(5, 5), CURTAIN_COLOR);
    assert!(
        patch_has_color(&curtain, protected_patch, CURTAIN_COLOR),
        "the resumed curtain retained visible client pixels"
    );
    assert!(
        !curtain.surfaces.contains(&program_commit),
        "the resumed curtain sampled the protected client's buffer"
    );
    assert_eq!(
        session.clock().elapsed(),
        before_sleep,
        "oracle and renderer progress advanced behaviour time"
    );
    session.roundtrip(&mut program);

    // The quarantine has passed, and still the first keystroke after the
    // resume is the wake gesture: a letter that reached the lock screen
    // would stand in front of the passphrase and make it wrong.
    session.advance(WAKE_QUARANTINE);
    session.tap(keys::X);
    assert!(
        unlock(&mut session),
        "the wake gesture reached the lock screen"
    );
    session.roundtrip(&mut program);
    assert!(
        patch_has_color(
            &session.render_output("Virtual-1"),
            protected_patch,
            PROGRAM_COLOR
        ),
        "unlock did not restore the original client's pixels at the same location"
    );
}

/// Blocks a real portal descriptor writer on a small socket mid-second-frame; sleep revokes the
/// stream before releasing logind's delay so the reader hits EOF and unlock cannot revive approval.
/// Marker readback verifies stream lifetime, not compositor pixels.
#[test]
fn external_sleep_revokes_a_backpressured_capture_and_unlock_does_not_revive_its_approval() {
    seeddesk_test_seal::seal_test!();
    const HANDLE: &str = "/org/freedesktop/portal/desktop/session/1_2/power";
    const FIRST: [u8; 4] = [31, 67, 113, 255];
    const SECOND: [u8; 4] = [41, 71, 127, 255];
    let mut session =
        start_from(HeadlessStart::default_display().application(launches::StandIn::seedterm()));
    session.enable_virtual_capture();
    let launch = super::private_bus::launch_terminal(&mut session);
    for call in [
        json!({"operation": "create_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": HANDLE}),
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": HANDLE, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    ] {
        let call = policy_call(&mut session, &launch, call);
        assert_eq!(
            policy_answer(&mut session, &call),
            json!({"outcome": "accepted"})
        );
    }
    let request = policy_call(
        &mut session,
        &launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": HANDLE}),
    );
    approve_only_monitor(&mut session);
    let approval = policy_answer(&mut session, &request);
    assert_eq!(approval["outcome"], "capture_approved", "{approval}");
    let capture = approval["capture"].as_u64().unwrap();
    let (mut reader, writer) = UnixStream::pair().expect("a live capture descriptor");
    reader.set_nonblocking(true).unwrap();
    let capacity: libc::c_int = 4096;
    // SAFETY: the live socket and one initialized integer are supplied with
    // their exact sizes. The kernel's resulting capacity is checked below.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                writer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const capacity).cast(),
                std::mem::size_of_val(&capacity) as libc::socklen_t,
            )
        },
        0
    );
    let mut actual_capacity: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&actual_capacity) as libc::socklen_t;
    // SAFETY: getsockopt receives writable storage of the declared size.
    assert_eq!(
        unsafe {
            libc::getsockopt(
                writer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw mut actual_capacity).cast(),
                &raw mut size,
            )
        },
        0
    );
    let begin = begin_stream(&mut session, &launch, HANDLE, capture, writer.into());
    let begun = policy_answer(&mut session, &begin);
    assert_eq!(begun["outcome"], "stream_started", "{begun}");
    let length =
        usize::try_from(begun["width"].as_u64().unwrap() * begun["height"].as_u64().unwrap() * 4)
            .unwrap();
    assert!(actual_capacity > 0 && (actual_capacity as usize) < length);
    let mut delivered = Vec::new();
    session.wait_for("the approved capture's first complete frame", |_| {
        let mut bytes = [0; 65536];
        while delivered.len() < length {
            let remaining = (length - delivered.len()).min(bytes.len());
            match reader.read(&mut bytes[..remaining]) {
                Ok(0) => panic!("the approved capture closed before delivering a frame"),
                Ok(count) => delivered.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => panic!("read a capture frame: {error}"),
            }
        }
        delivered.len() == length
    });
    assert!(delivered
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == FIRST));
    let interval = session.runtime.capture_streams[0].interval;
    assert_eq!(session.runtime.capture_streams[0].capture, capture);
    assert_eq!(session.runtime.capture_streams[0].frames, 1);
    session.advance(interval - MICROSECOND);
    assert_eq!(
        reader.read(&mut [0; 1]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    session.set_capture_color(SECOND);
    session.advance(MICROSECOND);
    session.wait_for(
        "the next frame reaching the deliberately full descriptor",
        |_| {
            let mut byte = 0_u8;
            // SAFETY: one writable byte is supplied for the live socket. Peeking
            // observes progress without releasing its deliberately held capacity.
            let count = unsafe {
                libc::recv(
                    reader.as_raw_fd(),
                    (&raw mut byte).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            match count {
                1 => true,
                0 => panic!("the capture ended before its held second frame"),
                _ => {
                    let error = io::Error::last_os_error();
                    assert!(
                        matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ),
                        "observe the held capture frame: {error}"
                    );
                    false
                }
            }
        },
    );
    let clock = session.clock().elapsed();
    let delay = held_delay(&session);
    let stopping = Arc::clone(&session.runtime.capture_streams[0].stopping);
    let discarded = Arc::clone(&session.runtime.capture_streams[0].discard_queued);
    let watch = session.services().watch();
    session.harness().on_next_output_clear(move |_| {
        assert!(stopping.load(Ordering::Acquire));
        assert!(discarded.is_raised());
        assert_eq!(watch.delay_held(delay), Some(true));
    });
    session.services().prepare_for_sleep(true);
    session.wait_for_the_power_thread("preparing with a live capture", |power| power.preparing);
    assert!(delay_held(&session, delay));
    // Poll power only so the writer completion channel stays queued and its JoinHandle observable.
    session.runtime.poll_power();
    let stream = session
        .runtime
        .capture_streams
        .iter()
        .find(|stream| stream.capture == capture)
        .expect("the writer completion has not been dispatched");
    assert!(stream.frames_out.is_none());
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    if let Some(writer) = stream.writer.as_ref() {
        assert!(
            writer
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(guard))
                .unwrap(),
            "the revoked writer did not exit"
        );
    }
    let mut tail = Vec::new();
    loop {
        let mut bytes = [0; 65536];
        match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(count) => tail.extend_from_slice(&bytes[..count]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("the finished writer did not close its sole descriptor: {error}"),
        }
    }
    assert!(
        !tail.is_empty() && tail.len() < length,
        "the revoked writer delivered its entire held frame"
    );
    assert!(tail
        .iter()
        .enumerate()
        .all(|(index, byte)| *byte == SECOND[index % 4]));
    session.settle();
    assert!(session.runtime.capture_streams.is_empty());
    assert!(session.runtime.wayland.desktop_captures.is_empty());
    let ended = session.logged("capture_stream_ended");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["capture"], capture);
    assert_eq!(ended[0]["frames"], 1);
    assert_eq!(ended[0]["outcome"], "completed");
    assert_eq!(session.generation_state()["portal_sessions"], json!([]));
    assert_eq!(session.clock().elapsed(), clock);

    session.services().prepare_for_sleep(false);
    session.wait_for("the protected capture's resume", |session| {
        session.power().resume_serial == 1
    });
    session.advance(WAKE_QUARANTINE);
    session.tap(keys::X);
    assert!(unlock(&mut session));
    let (mut refused_reader, destination) = UnixStream::pair().unwrap();
    refused_reader.set_nonblocking(true).unwrap();
    let stale = begin_stream(&mut session, &launch, HANDLE, capture, destination.into());
    assert_eq!(
        policy_answer(&mut session, &stale),
        json!({"outcome": "refused", "reason": "invalid_state"})
    );
    assert_eq!(refused_reader.read(&mut [0; 1]).unwrap(), 0);
    assert!(session.runtime.capture_streams.is_empty());
}

#[test]
fn a_brightness_key_and_the_power_page_each_reach_the_panel() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    let panel = &session.power().backlights[0];
    assert_eq!((panel.name.as_str(), panel.percent), (PANEL, 50));

    let before = session.power().last_result;
    session.tap(BRIGHTNESS_UP);
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    assert_eq!(
        session.services().brightness(),
        (PANEL_MAX * 55 / 100).to_string()
    );
    assert_eq!(session.power().backlights[0].percent, 55);

    let opener = super::display_confirmation::opener(&mut session);
    session.click(centre(&opener));
    let settings = session.inventory();
    let (_, power) = settings.one("the Power page's tab", |node| {
        node.role == "button" && node.label == "Power"
    });
    session.click(centre(power));
    settle_power_controls(&mut session);
    let overview = session.inventory();
    let (_, panel) = overview.one("the Panel brightness subpage", |node| {
        node.role == "button" && node.label == "Panel brightness"
    });
    session.click(centre(panel));
    let less = |session: &mut HeadlessSession| {
        session
            .inventory()
            .one("Brightness less", |node| {
                node.role == "button" && node.label == "Brightness less"
            })
            .1
            .clone()
    };
    // The controls stand still for at least half a second before they take
    // a press. The generation counts that down on its shared wake-ups from
    // the first one after the page opened, so it is over within a second.
    session.advance_through_wakes(CONTROLS_SETTLE - MICROSECOND);
    assert!(
        !less(&mut session).interaction.enabled,
        "the Power page's controls took a press before they stood still"
    );
    session.advance_through_wakes(CONTROLS_SETTLE + MICROSECOND);
    let button = less(&mut session);
    assert!(
        button.interaction.enabled,
        "the Power page's controls never took a press"
    );
    let before = session.power().last_result;
    session.click(centre(&button));
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Accepted
    );
    assert_eq!(session.services().brightness(), (PANEL_MAX / 2).to_string());
    assert_eq!(session.power().backlights[0].percent, 50);
    assert_eq!(
        session.services().brightness_requests(),
        [
            (
                "backlight".to_owned(),
                PANEL.to_owned(),
                PANEL_MAX * 55 / 100
            ),
            ("backlight".to_owned(), PANEL.to_owned(), PANEL_MAX / 2),
        ],
        "the panel was not set by logind for the login"
    );
}

/// Start-menu suspend locks first and calls SuspendWithFlags(1) (respecting inhibitors) as the
/// desktop account.
/// When logind refuses, the lock, client window, generation, and broker's held sleep delay all
/// remain.
#[test]
fn a_refused_suspend_keeps_the_lock_and_every_program() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut program, _, id) = program(&mut session);
    let generation = session.generation_process_id();
    let delay = held_delay(&session);
    session.services().refuse_suspend();

    session.tap(keys::LEFT_META);
    let menu = session.inventory();
    let (_, suspend) = menu.one("the Start menu's Suspend", |node| {
        node.role == "button" && node.label == "Suspend"
    });
    let before = session.power().last_result;
    session.click(centre(suspend));
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Inhibited
    );
    assert_eq!(session.services().suspends(), [1]);
    assert_eq!(session.services().sleep_modes(), [SleepMode::Suspend]);
    assert!(locked(&session), "a refused suspend took the lock down");
    assert!(
        still_mapped(&session, id),
        "a refused suspend ended a program"
    );
    session.roundtrip(&mut program);
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.broker_running());
    assert!(
        delay_held(&session, delay),
        "the broker let its delay go for a sleep that never came"
    );
    assert!(unlock(&mut session));
}

/// Broker never blocks on an in-flight generation exchange during sleep protection: it drops the
/// stalled request, secures the session, and releases logind's delay.
/// A new generation restores the locked desktop and window, terminates the stalled one, and drops
/// the key that was mid-exchange.
#[test]
fn a_stalled_generation_yields_to_sleep_protection_and_the_same_desktop_comes_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    session.expect_generation_failures();
    let stalled = session.generation_process_id();
    let uid = session.runtime.application_session.uid;
    let publication = PathBuf::from(format!("/run/user/{uid}/seeddesk/accepted-services"));
    let catalog = fs::read_link(&publication).expect("the accepted service catalog");
    let export_epoch = session.runtime.wayland.desktop.runtime_export_epoch();
    let delay = held_delay(&session);

    session.settle();
    let key_request = session
        .runtime
        .hold_desktop_answer_after_key_for_test(keys::W);
    // SAFETY: the generation is this test's own child, in its own PID
    // namespace.
    assert_eq!(unsafe { libc::kill(stalled, libc::SIGSTOP) }, 0);
    // Resume the stopped child on panic paths so teardown does not hang waiting on it.
    struct ResumeOnDrop(Option<libc::pid_t>);
    impl Drop for ResumeOnDrop {
        fn drop(&mut self) {
            if let Some(pid) = self.0 {
                // SAFETY: this is the stopped child this test owns.
                unsafe { libc::kill(pid, libc::SIGCONT) };
            }
        }
    }
    let mut resume_on_exit = ResumeOnDrop(Some(stalled));
    // Harness has no watchdog, so SIGCONT the stopped child after delay release (or hang-guard) so
    // it can exit.
    let watch = session.services().watch();
    let released = thread::spawn(move || {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let released =
            watch.await_released(delay, &|| seeddesk_test_seal::hang_guard::remaining(guard));
        // SAFETY: as above.
        unsafe { libc::kill(stalled, libc::SIGCONT) };
        released
    });

    // Dispatch only the physical input. The broker records the press serial
    // when it has sent this key to the generation. Protection can now
    // interrupt that exact exchange on every schedule.
    session.post_key_on(HEADLESS_KEYBOARD, keys::W, true);
    session.post_key_on(HEADLESS_KEYBOARD, keys::W, false);
    session.runtime.apply_input();
    assert!(
        key_request.press_serial().is_some(),
        "W was not handed over"
    );
    drop(key_request);
    session.services().prepare_for_sleep(true);
    session.settle();
    let released = released.join().expect("the stalled generation's watcher");
    resume_on_exit.0 = None;
    assert!(
        released,
        "the broker never let logind's delay go while its generation was stopped"
    );
    session.wait_for("the stopped generation to be ended", |_| {
        !generations::process_exists(stalled)
    });
    assert_eq!(session.logged("power_desktop_restored").len(), 1);
    assert!(session.generation_failure().is_none());
    assert_ne!(session.generation_process_id(), stalled);
    assert!(session.generation_runs_on_the_harness_clock());
    assert_ne!(
        session.runtime.wayland.desktop.runtime_export_epoch(),
        export_epoch
    );
    let replacement = fs::read_link(&publication).expect("the recovered service catalog");
    assert_ne!(replacement, catalog);
    assert!(replacement.join("services").is_dir());
    assert!(!catalog.exists(), "the retired catalog was not released");
    assert!(locked(&session), "the restored desktop is not locked");
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(still_mapped(&session, id), "the program's window went away");
    assert!(session.broker_running());

    session.services().prepare_for_sleep(false);
    session.wait_for("the resume", |session| session.power().resume_serial == 1);
    assert!(locked(&session));
    session.advance(WAKE_QUARANTINE);
    session.tap(keys::X);
    assert!(unlock(&mut session), "the restored desktop did not unlock");
}

/// logind failing a suspend it was asked for is reported as a failure, and
/// nothing else is asked in its place.
#[test]
fn a_failed_suspend_request_is_visible_and_keeps_the_lock_and_every_program() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    let delay = held_delay(&session);
    session
        .services()
        .refuse_sleep("org.freedesktop.DBus.Error.Failed");
    session.tap(keys::LEFT_META);
    let menu = session.inventory();
    let (_, suspend) = menu.one("the Start menu's Suspend", |node| {
        node.role == "button" && node.label == "Suspend"
    });
    let before = session.power().last_result;
    session.click(centre(suspend));
    assert_eq!(
        power_reply(&mut session, before).outcome,
        PowerOutcome::Failed
    );
    assert_eq!(session.services().sleep_modes(), [SleepMode::Suspend]);
    assert!(locked(&session));
    assert!(still_mapped(&session, id));
    assert!(delay_held(&session, delay));
    assert!(session.broker_running());
}

/// A store an earlier session wrote: displays blank after ten seconds without
/// physical input and power off after twenty, on battery and on AC alike,
/// and no automatic lock of their own.
fn idle_store() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [],
        "generation": {
            "hidden_bars": [],
            "pinned": [],
            "full_window_buttons": false,
            "lock_after_seconds": 0,
            "power": {
                "blank_battery_seconds": 10,
                "off_battery_seconds": 20,
                "blank_ac_seconds": 10,
                "off_ac_seconds": 20,
            },
        },
    }))
    .expect("a store document")
}

/// Displays lock before blanking at 10s and power off at 20s to the microsecond.
/// A key wakes the displays and starts the passphrase immediately; remaining keys arrive before any
/// frame renders or behaviour time advances.
#[test]
fn idle_blanks_then_powers_off_the_displays_and_typing_during_wake_unlocks() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(HeadlessStart::default_display().store(idle_store()));
    session.enable_software_rendering();
    let (mut program, window, id) = program(&mut session);
    let protected_patch = paint_program(&mut session, &mut program, window);
    let program_commit = session.window_buffer_commit(id).unwrap();
    session.tap(keys::LEFT_SHIFT);
    session.roundtrip(&mut program);
    program.state.events.clear();
    let last_input = session.clock().elapsed();
    let at = |session: &mut HeadlessSession, since: Duration| {
        let target = last_input + since;
        let now = session.clock().elapsed();
        session.advance_through_wakes(target - now);
    };

    at(&mut session, Duration::from_secs(10) - MICROSECOND);
    assert_eq!(session.power().display_power, DisplayPower::On);
    assert!(!locked(&session));
    at(&mut session, Duration::from_secs(10));
    assert_eq!(session.power().display_power, DisplayPower::Blank);
    assert!(
        locked(&session),
        "the displays blanked without locking first"
    );
    let blank = session.render_output("Virtual-1");
    assert!(
        blank
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [0, 0, 0, 255]),
        "the idle blank did not actually paint an opaque black output"
    );
    assert!(!blank.surfaces.contains(&program_commit));
    let unfinished_blank = session.submit_render("Virtual-1");
    at(&mut session, Duration::from_secs(20) - MICROSECOND);
    assert_eq!(session.power().display_power, DisplayPower::Blank);
    at(&mut session, Duration::from_secs(20));
    assert_eq!(session.power().display_power, DisplayPower::Off);
    assert!(session.try_complete_render(unfinished_blank).is_err());
    assert!(session.completed_render("Virtual-1").is_none());
    let changes = session
        .logged("power_display_changed")
        .iter()
        .map(|record| record["power"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(changes, ["Blank", "Off"]);

    let typing_started = session.clock().elapsed();
    let (first, rest) = HEADLESS_PASSPHRASE.split_at(1);
    session.type_text(first);
    assert_eq!(
        session.power().display_power,
        DisplayPower::On,
        "a key did not wake the displays"
    );
    session.type_text(rest);
    let curtain = session.render_output("Virtual-1");
    assert_eq!(curtain.pixel(5, 5), CURTAIN_COLOR);
    assert!(
        patch_has_color(&curtain, protected_patch, CURTAIN_COLOR),
        "the wake curtain retained visible client pixels"
    );
    assert!(!curtain.surfaces.contains(&program_commit));
    assert_ne!(
        curtain.identity.output_incarnation,
        blank.identity.output_incarnation
    );
    let rejected = session.runtime.authentication.password().rejections;
    session.tap(keys::ENTER);
    session.wait_for("the lock screen to answer its passphrase", |session| {
        !locked(session) || session.runtime.authentication.password().rejections > rejected
    });
    assert!(
        !locked(&session),
        "typing during display wake did not reach the password field"
    );
    assert_eq!(session.clock().elapsed(), typing_started);
    assert_eq!(session.power().display_power, DisplayPower::On);
    session.roundtrip(&mut program);
    assert!(
        !program
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Key { .. })),
        "password input reached the client behind the lock screen"
    );
    assert!(
        patch_has_color(
            &session.render_output("Virtual-1"),
            protected_patch,
            PROGRAM_COLOR
        ),
        "unlock did not restore the original client's pixels at the same location"
    );
}

/// A click that wakes a blanked display owns its whole pointer sequence, but
/// must not take the passphrase typed immediately afterwards with it.
#[test]
fn typing_immediately_after_a_pointer_wakes_a_blank_display_unlocks() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_from(HeadlessStart::default_display().store(idle_store()));
    session.tap(keys::LEFT_SHIFT);
    session.advance_through_wakes(Duration::from_secs(10));
    assert_eq!(session.power().display_power, DisplayPower::Blank);
    assert!(locked(&session));
    let typing_started = session.clock().elapsed();
    session.click(crate::model::Point { x: 640.0, y: 400.0 });
    assert_eq!(session.power().display_power, DisplayPower::On);
    assert!(unlock(&mut session), "the pointer wake swallowed typing");
    assert_eq!(session.clock().elapsed(), typing_started);
}

/// Removing the harness does not let an ordinary broker request bypass the
/// production rule that suspend and display-off require a protected session.
/// The service checkpoint makes the absence of a suspend call meaningful.
#[test]
fn power_operations_without_the_harness_still_require_a_protected_session() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    let checkpoint = session.runtime.power.service_checkpoint();
    let harness = session.runtime.application_session.harness.take();
    let mut replies = Vec::new();
    for operation in [
        PowerOperation::Suspend { request: 41 },
        PowerOperation::Sleep {
            request: 43,
            mode: crate::desktop_protocol::SleepMode::Hibernate,
        },
        PowerOperation::Sleep {
            request: 44,
            mode: crate::desktop_protocol::SleepMode::SuspendThenHibernate,
        },
        PowerOperation::Display {
            request: 42,
            power: DisplayPower::Off,
        },
    ] {
        session.runtime.handle_power_operation(operation);
        replies.push(session.runtime.wayland.desktop_power.last_result);
    }
    session.runtime.application_session.harness = harness;
    checkpoint.wait();
    assert_eq!(
        replies,
        [
            Some(PowerResult {
                request: 41,
                outcome: PowerOutcome::Failed
            }),
            Some(PowerResult {
                request: 43,
                outcome: PowerOutcome::Failed
            }),
            Some(PowerResult {
                request: 44,
                outcome: PowerOutcome::Failed
            }),
            Some(PowerResult {
                request: 42,
                outcome: PowerOutcome::Failed
            }),
        ]
    );
    assert!(session.services().suspends().is_empty());
    assert_eq!(session.power().display_power, DisplayPower::On);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    assert!(!locked(&session));
}

#[test]
fn hibernation_modes_keep_sleep_protection_while_the_action_reply_is_pending() {
    seeddesk_test_seal::seal_test!();
    pending_sleep_reply_keeps_protection(SleepMode::Hibernate);
}

#[test]
fn suspend_then_hibernate_keeps_sleep_protection_while_the_action_reply_is_pending() {
    seeddesk_test_seal::seal_test!();
    pending_sleep_reply_keeps_protection(SleepMode::SuspendThenHibernate);
}

fn pending_sleep_reply_keeps_protection(mode: SleepMode) {
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    session.wait_for("the new host sleep capability", |s| {
        s.power().can_sleep(mode)
    });
    let (mut client, _, window) = program(&mut session);
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock curtain", |s| locked(s));
    let delay = session.services().sleep_delays().last().unwrap().0;
    session.services().defer_sleep_reply(true);
    session
        .runtime
        .handle_power_operation(PowerOperation::Sleep { request: 700, mode });
    session.wait_for("the account's sleep request", |s| {
        s.services().sleep_modes() == [mode]
    });
    assert!(session.power().last_result.is_none_or(|r| r.request != 700));

    session.services().prepare_for_sleep(true);
    session.wait_for("protected sleep preparation", |s| {
        s.power().preparing && s.power().display_power == DisplayPower::Off && !delay_held(s, delay)
    });
    assert!(locked(&session));
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(still_mapped(&session, window));
    session.roundtrip(&mut client);

    session.services().prepare_for_sleep(false);
    session.wait_for("the protected resume before the reply", |s| {
        s.power().resume_serial == 1
            && s.power().display_power == DisplayPower::On
            && s.services()
                .sleep_delays()
                .iter()
                .any(|(serial, held)| *serial != delay && *held)
    });
    assert!(locked(&session));
    assert!(session.power().last_result.is_none_or(|r| r.request != 700));
    assert!(session
        .services()
        .sleep_delays()
        .iter()
        .any(|(serial, held)| *serial != delay && *held));
    session.services().defer_sleep_reply(false);
    session.wait_for("the action's own reply", |s| {
        s.power().last_result.is_some_and(|r| r.request == 700)
    });
    assert_eq!(
        session.power().last_result.unwrap().outcome,
        PowerOutcome::Accepted
    );
    assert_eq!(session.services().suspends(), [1]);
    assert!(still_mapped(&session, window));
    session.roundtrip(&mut client);
}

#[test]
fn a_host_that_cannot_hibernate_withholds_hibernation_without_a_fallback() {
    seeddesk_test_seal::seal_test!();
    withheld_hibernation_is_never_requested("na");
}

/// The host's own policy decides sleep for the desktop's account: hibernation
/// it reserves for someone who can type an administrator's password is not
/// offered, and SeedDesk grants itself nothing to get around that.
#[test]
fn hibernation_the_hosts_policy_reserves_for_an_administrator_is_never_requested() {
    seeddesk_test_seal::seal_test!();
    withheld_hibernation_is_never_requested("challenge");
}

fn withheld_hibernation_is_never_requested(answer: &'static str) {
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    session.services().withhold_hibernation(answer);
    session
        .runtime
        .handle_power_operation(PowerOperation::AskSleepModes);
    session.wait_for("the unavailable hibernation modes", |s| {
        !s.power().hibernate_available && !s.power().suspend_then_hibernate_available
    });
    assert!(session.power().suspend_available);
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock curtain", |s| locked(s));
    for (request, mode) in [
        (710, SleepMode::Hibernate),
        (711, SleepMode::SuspendThenHibernate),
    ] {
        session
            .runtime
            .handle_power_operation(PowerOperation::Sleep { request, mode });
        session.wait_for("the unavailable mode result", |s| {
            s.power().last_result.is_some_and(|r| r.request == request)
        });
        assert_eq!(
            session.power().last_result.unwrap().outcome,
            PowerOutcome::Unavailable
        );
    }
    assert!(session.services().sleep_modes().is_empty());
}

/// The notifier's failure reaches the same rollback and failure decision as
/// resource activation. A known foreign VT keeps clients alive for a bounded
/// wait; returning to the session VT ends it without reactivating a lost seat.
#[test]
fn a_lost_seat_authority_uses_session_failure_handling_and_retains_clients_on_a_foreign_vt() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    let window = program.create_window(&mut session, "Program", (500, 300), None);
    let id = session.window_id("Program");
    session.switch_away(1);
    session
        .runtime
        .handle_session_event(SessionEvent::SessionLost {
            errno: libc::ECONNRESET,
        });
    assert!(session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.input_suspended);
    assert!(still_mapped(&session, id));
    program.draw(&mut session, window);
    assert!(still_mapped(&session, id));
    // The real notifier was removed. Change only the observed kernel VT;
    // there is deliberately no ActivateSession event to rescue the broker.
    session.harness().switch_to(compositor_vt());
    session.runtime.maintain_lost_seat();
    assert!(!session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.input_suspended);
}

#[test]
fn a_lost_seat_authority_on_the_sessions_vt_stops_without_panicking() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    session
        .runtime
        .handle_session_event(SessionEvent::SessionLost {
            errno: libc::ECONNRESET,
        });
    assert!(!session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.input_suspended);
}

#[test]
fn a_lost_seat_on_a_foreign_vt_has_a_bounded_lifetime() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    session.switch_away(1);
    session
        .runtime
        .handle_session_event(SessionEvent::SessionLost { errno: libc::EPIPE });
    session.advance(Duration::from_secs(29));
    assert!(session.runtime.running.load(Ordering::SeqCst));
    session.advance(Duration::from_secs(1));
    assert!(!session.runtime.running.load(Ordering::SeqCst));
    assert!(session.runtime.input_suspended);
}

/// A refused account shutdown reaches the standing generation and keeps both
/// the client's window and the current lock state. No machine command runs.
#[test]
fn refused_account_shutdown_keeps_clients_and_publishes_the_refusal() {
    seeddesk_test_seal::seal_test!();
    refused_account_shutdown(false);
}

#[test]
fn refused_account_shutdown_keeps_the_lock_and_clients() {
    seeddesk_test_seal::seal_test!();
    refused_account_shutdown(true);
}

fn refused_account_shutdown(protect: bool) {
    let mut session = start_from(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    assert!(matches!(
        session.runtime.application_session.broker_credentials(),
        crate::broker_credentials::BrokerCredentials::Account(_)
    ));
    let (mut client, _, id) = program(&mut session);
    if protect {
        session.chord(&[keys::LEFT_META], keys::L);
        session.wait_for("the lock curtain", |s| locked(s));
    }
    let generation = session.generation_process_id();
    super::super::service_background::REFUSE_SESSION_COMMAND.with(|refused| refused.set(true));
    session
        .runtime
        .execute_session_directive(crate::desktop_protocol::SessionDirective::PowerOff);
    session.wait_for("the account power refusal", |s| {
        s.generation_state()["power"]["notice"] == "failed"
    });
    assert!(session.broker_running());
    assert_eq!(locked(&session), protect);
    assert!(still_mapped(&session, id));
    assert_eq!(session.generation_process_id(), generation);
    session.roundtrip(&mut client);
}
