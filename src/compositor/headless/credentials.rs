//! The credential check a headless session answers its lock screen with.
//!
//! It speaks the supervisor's own exchange — one masked prompt, one response,
//! one finished outcome — so the broker's admission floor, attempt identity
//! and cancellation all run exactly as they do around PAM. What it does not
//! do is ask PAM: it compares the response with the one passphrase the
//! harness chose, and it never sees a real person's secret.
//!
//! The fingerprint reader and the security key are the harness's own too.
//! Neither is present until a test enrolls it; an attempt against an absent
//! device ends at once, exactly as the real helper ends one for a machine with
//! no device policy. A present device says what a module says while it
//! waits, then waits for the test to touch it.

use crate::authentication::{Control, Update};
use crate::desktop_protocol::{
    AuthenticationOutcome, CredentialFault, SessionCredential, SessionPrompt, SessionPromptStyle,
};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex};

/// Optional scripting for the headless password check, so tests can hold a
/// verification in flight (as PAM's failure delay does) or script leading
/// informational and visible prompts without sleeps or wall-clock timers.
#[derive(Clone, Default)]
pub(in crate::compositor) struct ScriptedPassword(Arc<Mutex<ScriptedPasswordState>>);

#[derive(Default)]
struct ScriptedPasswordState {
    hold_after_answer: bool,
    leading_information: Option<String>,
    visible_question: bool,
    release: Option<seeddesk_wait::Sender<()>>,
}

impl ScriptedPassword {
    pub(in crate::compositor) fn hold_after_answer(&self, hold: bool) {
        self.0.lock().unwrap().hold_after_answer = hold;
    }

    pub(in crate::compositor) fn set_leading_information(&self, text: Option<&str>) {
        self.0.lock().unwrap().leading_information = text.map(str::to_owned);
    }

    pub(in crate::compositor) fn set_visible_question(&self, visible: bool) {
        self.0.lock().unwrap().visible_question = visible;
    }

    /// Whether a password attempt has received its answer and is waiting to
    /// finish.
    pub(in crate::compositor) fn waiting(&self) -> bool {
        self.0.lock().unwrap().release.is_some()
    }

    pub(in crate::compositor) fn release(&self) -> bool {
        let release = self.0.lock().unwrap().release.take();
        release.is_some_and(|release| release.send(()).is_ok())
    }
}

#[derive(Clone, Default)]
pub(in crate::compositor) struct ScriptedDevices(Arc<Mutex<[ScriptedDevice; 2]>>);

#[derive(Default)]
struct ScriptedDevice {
    present: bool,
    touch: Option<seeddesk_wait::Sender<bool>>,
    started: usize,
}

impl ScriptedDevices {
    fn index(credential: SessionCredential) -> usize {
        match credential {
            SessionCredential::Fingerprint => 0,
            SessionCredential::SecurityKey => 1,
            SessionCredential::Password => unreachable!("the password is not a device"),
        }
    }

    pub(in crate::compositor) fn enroll(&self, credential: SessionCredential) {
        self.0.lock().unwrap()[Self::index(credential)].present = true;
    }

    pub(in crate::compositor) fn touch(&self, credential: SessionCredential, known: bool) -> bool {
        let touch = self.0.lock().unwrap()[Self::index(credential)].touch.take();
        touch.is_some_and(|touch| touch.send(known).is_ok())
    }

    pub(in crate::compositor) fn waiting(&self, credential: SessionCredential) -> bool {
        self.0.lock().unwrap()[Self::index(credential)]
            .touch
            .is_some()
    }

    pub(in crate::compositor) fn started(&self, credential: SessionCredential) -> usize {
        self.0.lock().unwrap()[Self::index(credential)].started
    }
}

pub(in crate::compositor) fn start(
    passphrase: String,
    password: ScriptedPassword,
    devices: ScriptedDevices,
    credential: SessionCredential,
    mut publish: impl FnMut(Update) -> bool + Send + 'static,
) -> std::io::Result<seeddesk_wait::Sender<Control>> {
    let (sender, controls) = seeddesk_wait::sync_channel(1)?;
    if credential.is_device() {
        let (touch, touched) = seeddesk_wait::sync_channel(1)?;
        let present = {
            let mut devices = devices.0.lock().unwrap();
            let device = &mut devices[ScriptedDevices::index(credential)];
            device.started += 1;
            device.present
        };
        std::thread::Builder::new()
            .name("headless-device-check".to_owned())
            .spawn(move || {
                let outcome = if present {
                    scripted_device(
                        credential,
                        &devices,
                        touch,
                        &touched,
                        &controls,
                        &mut publish,
                    )
                } else {
                    AuthenticationOutcome::Faulted {
                        fault: CredentialFault::Unreadable,
                    }
                };
                publish(Update::Finished(outcome));
            })?;
        return Ok(sender);
    }
    let (hold_after_answer, leading_information, visible_question) = {
        let state = password.0.lock().unwrap();
        (
            state.hold_after_answer,
            state.leading_information.clone(),
            state.visible_question,
        )
    };
    let (release_sender, release_receiver) = seeddesk_wait::sync_channel(1)?;
    std::thread::Builder::new()
        .name("headless-credential-check".to_owned())
        .spawn(move || {
            let outcome = scripted_password(
                &passphrase,
                password,
                hold_after_answer,
                leading_information,
                visible_question,
                release_sender,
                &release_receiver,
                &controls,
                &mut publish,
            );
            publish(Update::Finished(outcome));
        })?;
    Ok(sender)
}

#[allow(clippy::too_many_arguments)]
fn scripted_password(
    passphrase: &str,
    password: ScriptedPassword,
    hold_after_answer: bool,
    leading_information: Option<String>,
    visible_question: bool,
    release_sender: seeddesk_wait::Sender<()>,
    release_receiver: &seeddesk_wait::Receiver<()>,
    controls: &seeddesk_wait::Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
) -> AuthenticationOutcome {
    let cancelled = AuthenticationOutcome::Faulted {
        fault: CredentialFault::Cancelled,
    };
    let mut serial = 1;
    if let Some(text) = leading_information {
        let info = SessionPrompt {
            serial,
            style: SessionPromptStyle::Information,
            text,
        };
        if !publish(Update::Prompt(info)) {
            return cancelled;
        }
        match controls.recv() {
            Ok(Control::Respond { serial: got, .. }) if got == serial => {}
            Ok(Control::Respond { .. }) => {
                return AuthenticationOutcome::Faulted {
                    fault: CredentialFault::Unreadable,
                };
            }
            Ok(Control::Cancel) | Err(_) => return cancelled,
        }
        serial += 1;
    }
    let prompt = SessionPrompt {
        serial,
        style: if visible_question {
            SessionPromptStyle::Visible
        } else {
            SessionPromptStyle::Masked
        },
        text: "Password: ".to_owned(),
    };
    if !publish(Update::Prompt(prompt)) {
        return cancelled;
    }
    match controls.recv() {
        Ok(Control::Respond {
            serial: got,
            response,
        }) if got == serial => {
            if hold_after_answer {
                password.0.lock().unwrap().release = Some(release_sender);
                // Drop this thread's handle before blocking so dropping the
                // session drops `release_sender` and unblocks cleanup cleanly.
                drop(password);
                let _ = release_receiver.recv();
            }
            if response.as_str() == passphrase {
                AuthenticationOutcome::Accepted
            } else {
                AuthenticationOutcome::Rejected {
                    retry_after_micros: 0,
                }
            }
        }
        Ok(Control::Respond { .. }) => AuthenticationOutcome::Faulted {
            fault: CredentialFault::Unreadable,
        },
        Ok(Control::Cancel) | Err(_) => cancelled,
    }
}

/// A present device: its instruction, its acknowledgement, then a touch or
/// the end of the conversation, whichever comes first.
fn scripted_device(
    credential: SessionCredential,
    devices: &ScriptedDevices,
    touch: seeddesk_wait::Sender<bool>,
    touched: &seeddesk_wait::Receiver<bool>,
    controls: &seeddesk_wait::Receiver<Control>,
    publish: &mut impl FnMut(Update) -> bool,
) -> AuthenticationOutcome {
    let cancelled = AuthenticationOutcome::Faulted {
        fault: CredentialFault::Cancelled,
    };
    let instruction = SessionPrompt {
        serial: 1,
        style: SessionPromptStyle::Information,
        text: match credential {
            SessionCredential::Fingerprint => "Place your finger on the fingerprint reader",
            _ => "Please touch the device.",
        }
        .to_owned(),
    };
    if !publish(Update::Prompt(instruction)) {
        return cancelled;
    }
    match controls.recv() {
        Ok(Control::Respond { serial: 1, .. }) => {}
        _ => return cancelled,
    }
    devices.0.lock().unwrap()[ScriptedDevices::index(credential)].touch = Some(touch);
    let outcome = loop {
        if let Ok(known) = touched.try_recv() {
            break if known {
                AuthenticationOutcome::Accepted
            } else {
                AuthenticationOutcome::Rejected {
                    retry_after_micros: 0,
                }
            };
        }
        match controls.try_recv() {
            Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => break cancelled,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if seeddesk_wait::first_ready(
            &[
                (touched.as_fd(), seeddesk_wait::Interest::Readable),
                (controls.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &seeddesk_wait::Forever,
        )
        .is_err()
        {
            break cancelled;
        }
    };
    devices.0.lock().unwrap()[ScriptedDevices::index(credential)].touch = None;
    outcome
}

#[cfg(test)]
mod tests {
    use super::super::private_bus::launch_terminal;
    use super::super::reload_services::authentication_call;
    use super::super::*;
    use crate::widget_inspection::WidgetAuthenticationPhase;
    use serde_json::json;

    fn session() -> HeadlessSession {
        let session = HeadlessSession::start_with(
            HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
                .host_keyboard("us", "", "")
                .application(launches::StandIn::seedterm())
                .capture_logs(),
        );
        let policy = session
            .runtime
            .wayland
            .desktop_keyboard
            .policy
            .as_ref()
            .unwrap();
        assert_eq!(policy.layout, "us");
        assert!(policy.variant.is_empty() && policy.options.is_empty());
        session
    }

    fn answer(session: &mut HeadlessSession, call: &ServiceCall, expected: &str) {
        let response: serde_json::Value = serde_json::from_slice(&session.answer(call)).unwrap();
        assert_eq!(response, json!({"answer": expected, "version": 1}));
        assert!(session.runtime.desktop_service_requests.is_empty());
    }

    fn no_secret(session: &mut HeadlessSession, secret: &str) {
        let inventory = session.ui_inventory();
        assert!(!format!(
            "{}{}{:?}{}{}",
            session.generation_state(),
            session.runtime.wayland.desktop_persistent_state,
            inventory,
            session.captured_logs(),
            session.stored().unwrap_or_default()
        )
        .contains(secret));
    }

    #[test]
    fn polkit_escape_answers_only_the_original_call_and_restores_its_keyboard() {
        seeddesk_test_seal::seal_test!();
        let mut session = session();
        assert!(
            !performance::recorder().private_input(),
            "private_input must be false before an administrator prompt opens"
        );
        let launch = launch_terminal(&mut session);
        let bus = session.private_bus(&launch);
        let mut terminal = session.connect_launch(&launch);
        terminal.create_window(&mut session, "Original terminal", (600, 400), None);
        let window = session.window_id("Original terminal");
        let generation = session.generation_process_id();
        let subject = bus.process_id() as u32;
        let original = authentication_call(&mut session, generation, subject, 71);
        // An automatic prompt absorbs Enter until its controls have settled.
        session.tap(keys::ENTER);
        assert!(!original.answered());
        session.advance(Duration::from_millis(500));
        assert!(
            session.runtime.wayland.desktop_appearance.credential_prompt,
            "the desktop's credential_prompt flag did not reach the broker"
        );
        assert!(
            performance::recorder().private_input(),
            "an open administrator password prompt must raise private_input"
        );
        let prompt = session.generation_state()["authentication"].clone();
        assert_eq!(prompt["conversation"], 71);
        assert_eq!(prompt["restore_focus"], window);
        assert_eq!(session.runtime.wayland.focused_window, None);
        assert!(!original.answered());
        let empty = session.runtime.wayland.desktop_scene.clone();
        terminal.forget_events(&mut session);
        const SECRET: &str = "EscapeRelayCanary734";
        session.type_text(SECRET);
        session.roundtrip(&mut terminal);
        assert!(
            terminal.keys().is_empty(),
            "the modal credential reached its caller"
        );
        let masked = session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .filter(|element| !empty.contains(element))
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            !masked.is_empty(),
            "the masked field did not consume the input"
        );

        // Typing advances the local credential revision. The competing call
        // must preserve the entire prompt as it stands after that input.
        let prompt = session.generation_state()["authentication"].clone();

        // A second admitted request gets its own refusal; it cannot complete
        // or replace the call that still owns the visible prompt.
        let competing = authentication_call(&mut session, generation, subject, 72);
        let refused: serde_json::Value =
            serde_json::from_slice(&session.answer(&competing)).unwrap();
        assert_eq!(refused, json!({"answer": "cancel", "version": 1}));
        assert!(!original.answered());
        assert_eq!(session.generation_state()["authentication"], prompt);
        session.advance(Duration::from_secs(2));
        assert!(
            !original.answered(),
            "a delayed observer completed an unanswered call"
        );
        session.tap(keys::ESCAPE);
        answer(&mut session, &original, "cancel");
        assert!(
            !session.runtime.wayland.desktop_appearance.credential_prompt,
            "closing the administrator prompt did not clear credential_prompt"
        );
        assert!(
            !performance::recorder().private_input(),
            "closing the administrator prompt must lower private_input"
        );
        assert!(
            performance::recorder().take_private_interval(),
            "the interval holding the dismissed prompt must drain as private"
        );
        assert!(
            !performance::recorder().take_private_interval(),
            "the interval after the prompt must not stay marked private"
        );
        assert_eq!(session.runtime.wayland.focused_window, Some(window));
        terminal.forget_events(&mut session);
        session.tap(45);
        session.roundtrip(&mut terminal);
        assert!(terminal.keys().contains(&(45, true)));
        no_secret(&mut session, SECRET);

        let fresh = authentication_call(&mut session, generation, subject, 73);
        assert_eq!(
            session.generation_state()["authentication"]["conversation"],
            73
        );
        assert!(
            masked
                .iter()
                .all(|element| !session.runtime.wayland.desktop_scene.contains(element)),
            "a new conversation retained the cancelled field"
        );
        assert!(!fresh.answered());
        session.advance(Duration::from_millis(500));
        assert!(session.runtime.wayland.desktop_appearance.credential_prompt);
        assert!(performance::recorder().private_input());
        const NEW_SECRET: &str = "NewRelayInput";
        session.type_text(NEW_SECRET);
        session.tap(keys::ENTER);
        answer(&mut session, &fresh, "submit");
        assert!(!session.runtime.wayland.desktop_appearance.credential_prompt);
        assert!(!performance::recorder().private_input());
        assert!(performance::recorder().take_private_interval());
        assert!(!performance::recorder().take_private_interval());
        assert_eq!(session.runtime.wayland.focused_window, Some(window));
        no_secret(&mut session, NEW_SECRET);
    }

    #[test]
    fn polkit_lock_cancels_the_original_call_before_unlock_and_the_next_prompt() {
        seeddesk_test_seal::seal_test!();
        let mut session = session();
        let launch = launch_terminal(&mut session);
        let bus = session.private_bus(&launch);
        let mut terminal = session.connect_launch(&launch);
        terminal.create_window(&mut session, "Locked caller", (600, 400), None);
        let generation = session.generation_process_id();
        let subject = bus.process_id() as u32;
        let original = authentication_call(&mut session, generation, subject, 81);
        assert!(!original.answered());
        const SECRET: &str = "LockedRelayCanary734";
        session.advance(Duration::from_millis(500));
        terminal.forget_events(&mut session);
        session.type_text(SECRET);
        session.chord(&[keys::LEFT_META], keys::L);
        answer(&mut session, &original, "cancel");
        assert!(session.generation_state()["authentication"].is_null());
        assert_eq!(
            session.runtime.wayland.desktop_appearance.scene_plane,
            ScenePlane::Exclusive
        );
        session.roundtrip(&mut terminal);
        assert!(
            terminal.keys().is_empty(),
            "locking leaked credential input to the caller"
        );
        no_secret(&mut session, SECRET);

        session.tap(keys::ENTER);
        session.wait_for("the distinct lock-screen credential prompt", |session| {
            session
                .ui_inventory()
                .sources
                .into_iter()
                .find(|source| source.window.is_none())
                .and_then(|source| source.authentication)
                .is_some_and(|auth| {
                    auth.phase == WidgetAuthenticationPhase::Prompt && auth.input_ready
                })
        });
        session.type_text(HEADLESS_PASSPHRASE);
        session.tap(keys::ENTER);
        session.wait_for("the accepted lock-screen credential", |session| {
            session.runtime.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
        });
        let fresh = authentication_call(&mut session, generation, subject, 82);
        assert_eq!(
            session.generation_state()["authentication"]["conversation"],
            82
        );
        assert!(!fresh.answered());
        session.tap(keys::ESCAPE);
        answer(&mut session, &fresh, "cancel");
        terminal.forget_events(&mut session);
        session.tap(45);
        session.roundtrip(&mut terminal);
        assert!(
            terminal.keys().contains(&(45, true)),
            "unlock did not restore the caller's keyboard"
        );
        no_secret(&mut session, SECRET);
    }

    fn scripted_devices(session: &HeadlessSession) -> super::ScriptedDevices {
        match &session.runtime.authentication.check {
            CredentialCheck::Scripted { devices, .. } => devices.clone(),
            CredentialCheck::Pam => unreachable!("a headless session scripts its credentials"),
        }
    }

    fn curtained(session: &HeadlessSession) -> bool {
        session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
    }

    /// Typing opens a password transaction alongside the reader without stopping it; fingerprint
    /// unlock withdraws the half-typed password transaction. An absent security key is queried
    /// once, not per keystroke.
    #[test]
    fn a_finger_touched_beside_a_half_typed_password_unlocks_and_withdraws_the_password() {
        seeddesk_test_seal::seal_test!();
        let mut session = session();
        let devices = scripted_devices(&session);
        devices.enroll(SessionCredential::Fingerprint);
        session.chord(&[keys::LEFT_META], keys::L);
        assert!(curtained(&session));
        session.wait_for("the reader to wait for a finger", |_| {
            devices.waiting(SessionCredential::Fingerprint)
        });
        session.wait_for("the absent key's attempt to end", |session| {
            session
                .runtime
                .authentication
                .slot(SessionCredential::SecurityKey)
                .active
                .is_none()
        });
        session.type_text("half");
        session.wait_for("the password's own transaction", |session| {
            session.runtime.authentication.password().active.is_some()
        });
        assert!(
            devices.waiting(SessionCredential::Fingerprint),
            "typing never stops the reader"
        );
        assert!(devices.touch(SessionCredential::Fingerprint, true));
        session.wait_for("the finger to unlock the session", |session| {
            !curtained(session)
        });
        session.wait_for("the password's transaction to be withdrawn", |session| {
            session.runtime.authentication.password().active.is_none()
        });
        assert_eq!(devices.started(SessionCredential::Fingerprint), 1);
        assert_eq!(
            devices.started(SessionCredential::SecurityKey),
            1,
            "an absent key is asked once at a lock, not at every key"
        );
        no_secret(&mut session, "half");
    }

    #[test]
    fn a_refused_finger_leaves_the_passwords_floor_alone_and_the_password_unlocks() {
        seeddesk_test_seal::seal_test!();
        let mut session = session();
        let devices = scripted_devices(&session);
        devices.enroll(SessionCredential::Fingerprint);
        session.chord(&[keys::LEFT_META], keys::L);
        session.wait_for("the reader to wait for a finger", |_| {
            devices.waiting(SessionCredential::Fingerprint)
        });
        assert!(devices.touch(SessionCredential::Fingerprint, false));
        session.wait_for("the reader's refusal", |session| {
            session
                .runtime
                .authentication
                .slot(SessionCredential::Fingerprint)
                .rejections
                == 1
        });
        assert!(curtained(&session), "a refused finger unlocks nothing");
        assert_eq!(session.runtime.authentication.password().rejections, 0);
        session.type_text(HEADLESS_PASSPHRASE);
        session.tap(keys::ENTER);
        session.wait_for("the password to unlock", |session| !curtained(session));
        assert_eq!(
            devices.started(SessionCredential::Fingerprint),
            1,
            "a refused reader is not asked again at the same lock"
        );
    }

    /// Cancelling a device attempt whose informational prompt was already
    /// acknowledged leaves the device's rejection count and minimum floor
    /// unchanged.
    #[test]
    fn cancelling_a_listening_device_keeps_its_rejection_count_at_zero() {
        seeddesk_test_seal::seal_test!();
        let mut session = session();
        let devices = scripted_devices(&session);
        devices.enroll(SessionCredential::Fingerprint);
        session.chord(&[keys::LEFT_META], keys::L);
        session.wait_for("the reader to wait for a finger", |_| {
            devices.waiting(SessionCredential::Fingerprint)
        });
        session.type_text(HEADLESS_PASSPHRASE);
        session.tap(keys::ENTER);
        session.wait_for("the password to unlock", |session| !curtained(session));
        session.wait_for("the cancelled reader check to end", |session| {
            session
                .runtime
                .authentication
                .slot(SessionCredential::Fingerprint)
                .active
                .is_none()
        });
        let slot = session
            .runtime
            .authentication
            .slot(SessionCredential::Fingerprint);
        assert_eq!(slot.rejections, 0);
        let ready = slot.ready_at.expect("the cancelled reader set a floor");
        assert_eq!(
            ready.saturating_duration_since(crate::clock::behaviour()),
            MIN_AUTHENTICATION_INTERVAL
        );
    }
}
