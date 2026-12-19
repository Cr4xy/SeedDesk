use super::*;

// Runs fingerprint and security-key PAM transactions alongside the password so neither blocks
// typing and any success unlocks and cancels the rest.
// Because fprintd trusts any USB device cloning the reader's identity, any USB arrival after the
// curtain rises distrusts the reader until the next lock (pre-lock devices are out of scope).

/// Device attempts are named in a space of their own, far above anything the
/// password's counter reaches, so a response or a cancellation names exactly
/// one transaction whichever credential it belongs to.
const DEVICE_ATTEMPT_BASE: u64 = 1 << 62;

/// Three failed scans per lock, counted from the module's error messages:
/// pam_fprintd shows one for every unmatched finger and for every scan it
/// cannot use, and none while it waits or when it times out.
const FINGERPRINT_FAILURES_PER_LOCK: u8 = 3;

thread_local! {
    /// What each running device's module has said, kept in the process for
    /// the reason the password conversation is: a module's words do not
    /// travel in migrated or inspected state.
    static LOCK_DEVICE_TALK: RefCell<[DeviceTalk; 2]> = RefCell::new(Default::default());
    /// The highest device attempt name this process has used, so a lock that
    /// follows an unlock never reuses a name whose late answer may still be
    /// on its way.
    static DEVICE_ATTEMPTS: Cell<u64> = const { Cell::new(0) };
    /// The watch over USB arrivals opened as this lock's curtain went up. It
    /// is the process's, like the device talk: a process that took over a lock
    /// it did not raise holds none, and cannot say what arrived before it.
    static LOCK_USB_WATCH: RefCell<Option<UsbWatch>> = const { RefCell::new(None) };
}

/// Poll interval to drain kernel USB events before socket overflow causes false arrivals.
const USB_WATCH_LOOK_MICROS: u64 = 60 * MICROS_PER_SECOND;

#[cfg(not(test))]
use seeddesk_session_policy::usb_arrivals::ArrivalWatch as UsbWatch;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_USB_WATCH_OPENS: Cell<bool> = const { Cell::new(true) };
    pub(super) static TEST_USB_ARRIVED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
struct UsbWatch;

#[cfg(test)]
impl UsbWatch {
    fn open() -> std::io::Result<Self> {
        if TEST_USB_WATCH_OPENS.with(Cell::get) {
            Ok(Self)
        } else {
            Err(std::io::Error::other("this test has no USB announcements"))
        }
    }

    fn arrived(&self) -> bool {
        TEST_USB_ARRIVED.with(|arrived| arrived.replace(false))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderWatch {
    /// No USB device arrived since the curtain went up.
    Quiet,
    /// One did: the reader may be an imitation.
    Arrived,
    /// This process holds no watch over this lock, so it cannot tell.
    Unwatched,
}

fn look_for_usb_arrivals() -> ReaderWatch {
    LOCK_USB_WATCH.with(|watch| match watch.borrow().as_ref() {
        None => ReaderWatch::Unwatched,
        Some(watch) if watch.arrived() => ReaderWatch::Arrived,
        Some(_) => ReaderWatch::Quiet,
    })
}

/// Records what the watch said. A reader nobody watched is treated like one
/// that is not there: it is never asked, and nothing is said about it.
fn heed_reader_watch(fingerprint: &mut LockDevice, heard: ReaderWatch) {
    match heard {
        ReaderWatch::Quiet => {}
        ReaderWatch::Arrived => fingerprint.distrusted = true,
        ReaderWatch::Unwatched => fingerprint.absent = true,
    }
}

fn reader_in_play(fingerprint: LockDevice) -> bool {
    !(fingerprint.absent || fingerprint.retired || fingerprint.distrusted)
}

fn watch_usb_arrivals() -> Option<UsbWatch> {
    UsbWatch::open()
        .inspect_err(|error| {
            eprintln!(
                "lock_usb_watch_unavailable error={error} fingerprint unlock is off for this lock"
            );
        })
        .ok()
}

// The generation's own lock tests drive exact action sequences, so devices
// stay out of them unless a test asks for them; the device tests do.
#[cfg(test)]
thread_local! {
    pub(super) static LOCK_DEVICES_IN_TESTS: Cell<bool> = const { Cell::new(false) };
}

fn devices_enabled() -> bool {
    #[cfg(test)]
    return LOCK_DEVICES_IN_TESTS.with(Cell::get);
    #[cfg(not(test))]
    true
}

#[derive(Default)]
struct DeviceTalk {
    attempt: Option<u64>,
    serial: u64,
    error: Option<String>,
}

const DEVICES: [SessionCredential; 2] = [
    SessionCredential::Fingerprint,
    SessionCredential::SecurityKey,
];

fn talk_index(credential: SessionCredential) -> usize {
    match credential {
        SessionCredential::SecurityKey => 1,
        _ => 0,
    }
}

fn device(devices: &LockDevices, credential: SessionCredential) -> LockDevice {
    match credential {
        SessionCredential::SecurityKey => devices.security_key,
        _ => devices.fingerprint,
    }
}

fn device_mut(devices: &mut LockDevices, credential: SessionCredential) -> &mut LockDevice {
    match credential {
        SessionCredential::SecurityKey => &mut devices.security_key,
        _ => &mut devices.fingerprint,
    }
}

fn device_of(state: &DesktopState, attempt: u64) -> Option<SessionCredential> {
    let lock = generation_state(state).lock?;
    DEVICES
        .into_iter()
        .find(|credential| device(&lock.devices, *credential).checking == Some(attempt))
}

fn update_device(
    state: &mut DesktopState,
    credential: SessionCredential,
    change: impl FnOnce(&mut LockDevice),
) {
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            change(device_mut(&mut lock.devices, credential));
        }
    });
}

/// Forgets every device conversation and the watch over USB arrivals, as a
/// replacement process starts without them.
#[cfg(test)]
pub(super) fn forget_lock_device_talk() {
    DEVICES.into_iter().for_each(forget_talk);
    LOCK_USB_WATCH.with(|watch| watch.borrow_mut().take());
}

fn forget_talk(credential: SessionCredential) {
    LOCK_DEVICE_TALK.with(|talk| talk.borrow_mut()[talk_index(credential)] = DeviceTalk::default());
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CurtainOrigin {
    /// This process raised it, and can watch for USB arrivals from then on.
    Raised,
    /// It went up before this process started, so what was plugged in
    /// between then and now is unknown.
    TakenOver,
}

/// Starts a new lock with eligible devices and a fresh USB watch; re-raising a curtain over a
/// standing lock (e.g. before sleep) keeps its watch, arrival state, refusals, and failure counts.
/// A taken-over lock opens no watch and omits the reader.
pub(super) fn fresh_lock_devices(previous: Option<Lock>, origin: CurtainOrigin) -> LockDevices {
    let mut fingerprint = LockDevice::default();
    let mut security_key = LockDevice::default();
    match previous {
        Some(lock) => {
            let LockDevice {
                distrusted,
                retired,
                failed_scans,
                ..
            } = lock.devices.fingerprint;
            fingerprint.distrusted = distrusted;
            fingerprint.retired = retired;
            fingerprint.failed_scans = failed_scans;
            security_key.retired = lock.devices.security_key.retired;
        }
        None => {
            let watch = match origin {
                CurtainOrigin::Raised => watch_usb_arrivals(),
                CurtainOrigin::TakenOver => {
                    heed_reader_watch(&mut fingerprint, ReaderWatch::Unwatched);
                    None
                }
            };
            LOCK_USB_WATCH.with(|held| *held.borrow_mut() = watch);
        }
    }
    LockDevices {
        next_attempt: previous.map_or(0, |lock| lock.devices.next_attempt),
        armed: true,
        fingerprint,
        security_key,
    }
}

/// Stops believing the reader once a USB device has arrived, withdrawing an
/// attempt it has out, and keeps the watch read often enough to never
/// overflow. Run at the end of every request, before any device is asked.
fn watch_lock_reader(state: &mut DesktopState) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    if !reader_in_play(lock.devices.fingerprint) {
        return DesktopAction::None;
    }
    let heard = look_for_usb_arrivals();
    if heard == ReaderWatch::Quiet {
        request_wake(state, USB_WATCH_LOOK_MICROS);
        return DesktopAction::None;
    }
    forget_talk(SessionCredential::Fingerprint);
    update_device(state, SessionCredential::Fingerprint, |fingerprint| {
        fingerprint.checking = None;
        fingerprint.listening = false;
        heed_reader_watch(fingerprint, heard);
    });
    lock.devices
        .fingerprint
        .checking
        .map_or(DesktopAction::None, |attempt| {
            DesktopAction::CancelSessionAuthentication { attempt }
        })
}

/// Something happened at the screen: a resting device is worth asking again.
pub(super) fn arm_lock_devices(state: &mut DesktopState) {
    if generation_state(state)
        .lock
        .is_some_and(|lock| !lock.devices.armed)
    {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.devices.armed = true;
            }
        });
    }
}

/// Security keys announce as keyboard-class devices, so hotplugging one must re-arm devices.
pub(super) fn lock_keyboards_changed(state: &mut DesktopState) {
    if generation_state(state).lock.is_none() {
        return;
    }
    update_device(state, SessionCredential::SecurityKey, |key| {
        key.absent = false
    });
    arm_lock_devices(state);
}

/// Opens a transaction for every device that is armed, idle and still worth
/// asking. Run once at the end of every request, so whatever woke the screen
/// in that request is answered by it.
pub(super) fn drive_lock_devices(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).lock.is_none() || !devices_enabled() {
        return DesktopAction::None;
    }
    let mut actions = vec![watch_lock_reader(state)];
    let Some(lock) = generation_state(state).lock else {
        return desktop_actions(actions);
    };
    if !lock.devices.armed {
        return desktop_actions(actions);
    }
    let mut devices = lock.devices;
    devices.armed = false;
    for credential in DEVICES {
        let current = device(&devices, credential);
        if current.checking.is_some()
            || current.absent
            || current.retired
            || current.distrusted
            || current.cooldown_micros > 0
        {
            continue;
        }
        let number = devices
            .next_attempt
            .max(DEVICE_ATTEMPTS.with(Cell::get))
            .saturating_add(1);
        devices.next_attempt = number;
        DEVICE_ATTEMPTS.with(|used| used.set(number));
        let attempt = DEVICE_ATTEMPT_BASE.saturating_add(number);
        let entry = device_mut(&mut devices, credential);
        entry.checking = Some(attempt);
        entry.listening = false;
        LOCK_DEVICE_TALK.with(|talk| {
            talk.borrow_mut()[talk_index(credential)] = DeviceTalk {
                attempt: Some(attempt),
                ..DeviceTalk::default()
            }
        });
        actions.push(DesktopAction::AuthenticateSession {
            attempt,
            credential,
        });
    }
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.devices = devices;
        }
    });
    desktop_actions(actions)
}

/// Handles a device PAM prompt (`None` if not a device's): acknowledges instructions/errors
/// immediately so the module keeps waiting, but retires any device asking for input
/// (PIN/passphrase) since it cannot share the password field.
/// Counts failed scans on prompt arrival so subsequent sleep or timeout cannot erase them.
pub(super) fn receive_device_prompt(
    state: &mut DesktopState,
    attempt: u64,
    prompt: &SessionPrompt,
) -> Option<DesktopAction> {
    let credential = device_of(state, attempt)?;
    let follows = LOCK_DEVICE_TALK.with(|talk| {
        let talk = &talk.borrow()[talk_index(credential)];
        talk.attempt == Some(attempt) && prompt.serial == talk.serial + 1
    });
    let informational = matches!(
        prompt.style,
        SessionPromptStyle::Information | SessionPromptStyle::Error
    );
    if !prompt.valid() || !follows || !informational {
        forget_talk(credential);
        update_device(state, credential, |device| {
            device.checking = None;
            device.listening = false;
            device.absent = true;
        });
        return Some(DesktopAction::CancelSessionAuthentication { attempt });
    }
    if credential == SessionCredential::Fingerprint && prompt.style == SessionPromptStyle::Error {
        update_device(state, credential, |device| {
            device.failed_scans = device.failed_scans.saturating_add(1);
        });
        if device(&generation_state(state).lock?.devices, credential).failed_scans
            >= FINGERPRINT_FAILURES_PER_LOCK
        {
            forget_talk(credential);
            update_device(state, credential, |device| {
                device.checking = None;
                device.listening = false;
                device.retired = true;
            });
            return Some(DesktopAction::CancelSessionAuthentication { attempt });
        }
    }
    LOCK_DEVICE_TALK.with(|talk| {
        let talk = &mut talk.borrow_mut()[talk_index(credential)];
        talk.serial = prompt.serial;
        if prompt.style == SessionPromptStyle::Error {
            talk.error = Some(prompt.text.clone());
        }
    });
    update_device(state, credential, |device| device.listening = true);
    Some(DesktopAction::RespondSession {
        attempt,
        prompt: prompt.serial,
        response: SessionResponse::empty(),
    })
}

pub(super) fn resolve_device_attempt(
    state: &mut DesktopState,
    attempt: u64,
    outcome: AuthenticationOutcome,
) -> Option<DesktopAction> {
    let credential = device_of(state, attempt)?;
    let spoke = device(&generation_state(state).lock?.devices, credential).listening;
    // Drain kernel USB arrivals before accepting a fingerprint match to block hotplug spoofing.
    let heard = if credential == SessionCredential::Fingerprint
        && outcome == AuthenticationOutcome::Accepted
    {
        look_for_usb_arrivals()
    } else {
        ReaderWatch::Quiet
    };
    forget_talk(credential);
    update_device(state, credential, |device| {
        device.checking = None;
        device.listening = false;
        match outcome {
            AuthenticationOutcome::Accepted => heed_reader_watch(device, heard),
            AuthenticationOutcome::Rejected { .. } => device.retired = true,
            AuthenticationOutcome::Deferred { retry_after_micros } => {
                device.cooldown_micros = retry_after_micros.clamp(1, MAX_LOCK_COOLDOWN_MICROS);
            }
            // Withdrawn by the broker, a suspend or this screen: the device is
            // simply resting until something happens at the screen again.
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::Cancelled,
            } => {}
            // A module that ended without saying a word has nothing to wait
            // on here. One that did, and then gave up — the reader's own
            // timeout, most often — is resting.
            AuthenticationOutcome::Faulted { fault } => {
                if matches!(
                    fault,
                    CredentialFault::AccountRefused
                        | CredentialFault::TokenExpired
                        | CredentialFault::AttemptsExceeded
                ) {
                    device.retired = true;
                } else if !spoke {
                    device.absent = true;
                }
            }
        }
    });
    if outcome == AuthenticationOutcome::Accepted && heard == ReaderWatch::Quiet {
        return Some(unlock_by_device(state, attempt));
    }
    Some(DesktopAction::None)
}

pub(super) fn cancel_lock_devices(state: &mut DesktopState) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    let mut actions = Vec::new();
    for credential in DEVICES {
        forget_talk(credential);
        if let Some(attempt) = device(&lock.devices, credential).checking {
            actions.push(DesktopAction::CancelSessionAuthentication { attempt });
        }
        update_device(state, credential, |device| {
            device.checking = None;
            device.listening = false;
        });
    }
    desktop_actions(actions)
}

/// The device attempts still out other than `except`, for the unlock that
/// makes them pointless.
pub(super) fn device_cancellations(lock: Lock, except: Option<u64>) -> Vec<DesktopAction> {
    DEVICES
        .into_iter()
        .filter_map(|credential| device(&lock.devices, credential).checking)
        .filter(|attempt| Some(*attempt) != except)
        .map(|attempt| DesktopAction::CancelSessionAuthentication { attempt })
        .collect()
}

pub(super) fn advance_lock_devices(state: &mut DesktopState, elapsed_micros: u64) {
    let Some(lock) = generation_state(state).lock else {
        return;
    };
    if DEVICES
        .into_iter()
        .all(|credential| device(&lock.devices, credential).cooldown_micros == 0)
    {
        return;
    }
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            for credential in DEVICES {
                let device = device_mut(&mut lock.devices, credential);
                if device.cooldown_micros > 0 {
                    device.cooldown_micros = device.cooldown_micros.saturating_sub(elapsed_micros);
                    if device.cooldown_micros == 0 {
                        lock.devices.armed = true;
                    }
                }
            }
        }
    });
}

/// Restates the devices against what this process really holds. An attempt
/// inherited from a replaced generation died with its conversation, and the
/// broker has already withdrawn it, so it is forgotten and asked again.
pub(super) fn settle_lock_devices(state: &mut DesktopState) {
    let Some(lock) = generation_state(state).lock else {
        DEVICES.into_iter().for_each(forget_talk);
        LOCK_USB_WATCH.with(|watch| watch.borrow_mut().take());
        return;
    };
    // A process that took this lock over from another holds no watch: what
    // arrived before it started is unknown, so the reader is not asked.
    if devices_enabled()
        && reader_in_play(lock.devices.fingerprint)
        && LOCK_USB_WATCH.with(|watch| watch.borrow().is_none())
    {
        update_device(state, SessionCredential::Fingerprint, |fingerprint| {
            heed_reader_watch(fingerprint, ReaderWatch::Unwatched);
        });
    }
    for credential in DEVICES {
        let Some(attempt) = device(&lock.devices, credential).checking else {
            continue;
        };
        let known = LOCK_DEVICE_TALK
            .with(|talk| talk.borrow()[talk_index(credential)].attempt == Some(attempt));
        if !known {
            update_generation_state(state, |generation| {
                if let Some(lock) = generation.lock.as_mut() {
                    let device = device_mut(&mut lock.devices, credential);
                    device.checking = None;
                    device.listening = false;
                    lock.devices.armed = true;
                }
            });
        }
    }
}

/// The line under the field while nothing has been typed: which devices are
/// listening besides the field.
pub(super) fn lock_device_invitation(lock: Lock) -> Option<&'static str> {
    let listening = |credential| {
        let device = device(&lock.devices, credential);
        device.checking.is_some() && device.listening
    };
    match (
        listening(SessionCredential::Fingerprint),
        listening(SessionCredential::SecurityKey),
    ) {
        (true, true) => Some(ui_static(
            "Type your password, or use your fingerprint or security key",
        )),
        (true, false) => Some(ui_static(
            "Type your password, or touch the fingerprint reader",
        )),
        (false, true) => Some(ui_static("Type your password, or touch your security key")),
        (false, false) => None,
    }
}

/// Formats device errors and permanent-for-this-lock refusal/distrust notices for the message
/// block; active listeners are shown under the field by `lock_device_invitation`.
pub(super) fn lock_device_messages(lock: Lock) -> Vec<String> {
    let mut lines = Vec::new();
    for credential in DEVICES {
        let current = device(&lock.devices, credential);
        if current.distrusted {
            lines.push(
                ui_static(
                    "A USB device was connected while the screen was locked, so fingerprints are not accepted until the next lock.",
                )
                .to_owned(),
            );
        } else if current.retired {
            lines.push(
                match credential {
                    SessionCredential::Fingerprint => ui_static(
                        "Fingerprint not recognized. Fingerprints are not accepted until the next lock.",
                    ),
                    _ => ui_static(
                        "The security key was not accepted. Security keys are not accepted until the next lock.",
                    ),
                }
                .to_owned(),
            );
        } else if current.checking.is_some() {
            if let Some(error) =
                LOCK_DEVICE_TALK.with(|talk| talk.borrow()[talk_index(credential)].error.clone())
            {
                lines.push(error);
            }
        }
    }
    lines
}
