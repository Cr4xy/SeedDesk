//! Guest-observed keyboard, pointer-button, and wheel delivery.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    os::fd::AsRawFd,
    process::{Child, Stdio},
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use super::guest::Guest;
use super::process::shell_quote;
use super::request::VmRequestStop;
use crate::vm_bridge::VmPointerButton;

/// The exact content-free evdev follower exercised by the acceptance guest.
const INPUT_STATE_OBSERVER_SOURCE: &str =
    include_str!("../../../../tests/vm/input_state_observer.py");

/// A loaded guest gets this long to report one physical input boundary.
pub(super) const INPUT_STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Resubmit stalled key before desktop repeat delay turns short press into repeats.
const INPUT_STATE_EARLY_RETRY: Duration = Duration::from_millis(200);
const INPUT_OBSERVER_START_TIMEOUT: Duration = Duration::from_secs(15);
const INPUT_OBSERVER_POLL_INTERVAL: Duration = Duration::from_millis(10);
const GUEST_INPUT_STATE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_input_state");
const GUEST_INPUT_OBSERVER_START: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_input_observer_start");
const MAX_INPUT_OBSERVER_RECORD_BYTES: usize = 512;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;

/// Every button the shared observer reports, including the acceptance
/// harness's side-button probe. Observation does not grant a new input action.
const ACKNOWLEDGED_POINTER_BUTTON_CODES: &[u16] = &[0x110, 0x111, 0x112, 0x113];

/// Keep declaration plain: conformance test parses this table directly against
/// tests/vm/input_state_observer.py.
pub(super) const ACKNOWLEDGED_QCODES: &[(&str, u16)] = &[
    ("esc", 1),
    ("1", 2),
    ("2", 3),
    ("3", 4),
    ("4", 5),
    ("5", 6),
    ("6", 7),
    ("7", 8),
    ("8", 9),
    ("9", 10),
    ("0", 11),
    ("minus", 12),
    ("equal", 13),
    ("backspace", 14),
    ("tab", 15),
    ("q", 16),
    ("w", 17),
    ("e", 18),
    ("r", 19),
    ("t", 20),
    ("y", 21),
    ("u", 22),
    ("i", 23),
    ("o", 24),
    ("p", 25),
    ("bracket_left", 26),
    ("bracket_right", 27),
    ("ret", 28),
    ("ctrl", 29),
    ("a", 30),
    ("s", 31),
    ("d", 32),
    ("f", 33),
    ("g", 34),
    ("h", 35),
    ("j", 36),
    ("k", 37),
    ("l", 38),
    ("semicolon", 39),
    ("apostrophe", 40),
    ("grave_accent", 41),
    ("shift", 42),
    ("backslash", 43),
    ("z", 44),
    ("x", 45),
    ("c", 46),
    ("v", 47),
    ("b", 48),
    ("n", 49),
    ("m", 50),
    ("comma", 51),
    ("dot", 52),
    ("slash", 53),
    ("shift_r", 54),
    ("alt", 56),
    ("spc", 57),
    ("f1", 59),
    ("f2", 60),
    ("f3", 61),
    ("f4", 62),
    ("f5", 63),
    ("f6", 64),
    ("f7", 65),
    ("f8", 66),
    ("f9", 67),
    ("f10", 68),
    ("less", 86),
    ("f11", 87),
    ("f12", 88),
    ("ctrl_r", 97),
    ("print", 99),
    ("alt_r", 100),
    ("home", 102),
    ("up", 103),
    ("pgup", 104),
    ("left", 105),
    ("right", 106),
    ("end", 107),
    ("down", 108),
    ("pgdn", 109),
    ("insert", 110),
    ("delete", 111),
    ("meta_l", 125),
    ("meta_r", 126),
    ("compose", 127),
];

#[derive(Clone, Copy)]
pub(super) enum InputCancellation<'a> {
    None,
    Boot(&'a std::sync::atomic::AtomicBool),
    Request(VmRequestStop<'a>),
}

impl InputCancellation<'_> {
    fn ensure_running(self, context: &str) -> Result<()> {
        use std::sync::atomic::Ordering;
        match self {
            Self::None => Ok(()),
            Self::Boot(stop) => {
                ensure!(
                    !stop.load(Ordering::Acquire),
                    "the VM lab grant ended {context}"
                );
                Ok(())
            }
            Self::Request(stop) => stop.ensure_running(context),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct InputDelivery {
    transport_operations_accepted: u32,
    transport_release_operations_accepted: u32,
    guest_boundaries_observed: u32,
    releases_observed: u32,
}

impl InputDelivery {
    pub(super) fn fields(self) -> Value {
        self.fields_with_outcome(true, true, None)
    }

    fn fields_with_outcome(
        self,
        transport_accepted: bool,
        guest_observed: bool,
        failed_at: Option<&str>,
    ) -> Value {
        json!({
            "transport": {
                "kind": "qemu_input_event",
                "accepted": transport_accepted,
                "operations_accepted": self.transport_operations_accepted,
                "release_operations_accepted": self.transport_release_operations_accepted,
            },
            "guest_observation": {
                "kind": "linux_evdev",
                "observed": guest_observed,
                "boundaries_observed": self.guest_boundaries_observed,
                "releases_observed": self.releases_observed,
            },
            "failed_at": failed_at,
        })
    }

    pub(super) fn cancelled(self, error: anyhow::Error) -> anyhow::Error {
        self.failure(
            "cancellation",
            self.transport_operations_accepted > 0,
            self.guest_boundaries_observed > 0,
            format!("{error:#}"),
        )
    }

    /// Preserve input-delivery evidence when the later effect or observation
    /// of an already acknowledged gesture fails.
    pub(super) fn downstream_failure(self, error: anyhow::Error) -> anyhow::Error {
        self.failure(
            "result_observation",
            self.transport_operations_accepted > 0,
            self.guest_boundaries_observed > 0,
            format!("{error:#}"),
        )
    }

    fn failure(
        self,
        boundary: &'static str,
        transport_accepted: bool,
        guest_observed: bool,
        detail: String,
    ) -> anyhow::Error {
        InputDeliveryFailure {
            delivery: self,
            boundary,
            transport_accepted,
            guest_observed,
            detail,
        }
        .into()
    }
}

#[derive(Debug)]
struct InputDeliveryFailure {
    delivery: InputDelivery,
    boundary: &'static str,
    transport_accepted: bool,
    guest_observed: bool,
    detail: String,
}

impl std::fmt::Display for InputDeliveryFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for InputDeliveryFailure {}

pub(super) fn input_delivery_failure(error: &anyhow::Error) -> Option<Value> {
    error.downcast_ref::<InputDeliveryFailure>().map(|failure| {
        failure.delivery.fields_with_outcome(
            failure.transport_accepted,
            failure.guest_observed,
            Some(failure.boundary),
        )
    })
}

#[derive(Clone, Copy, Debug)]
struct KeyState {
    available: bool,
    held: bool,
}

#[derive(Clone, Copy, Debug)]
struct RelativeState {
    available: bool,
    sequence: u64,
    value: i64,
}

trait InputObserverRead: Read + AsRawFd + std::os::fd::AsFd {}
impl<T: Read + AsRawFd + std::os::fd::AsFd> InputObserverRead for T {}

/// One persistent SSH channel reading the guest kernel's evdev state.
pub(super) struct InputStateObserver {
    process: Option<Child>,
    reader: Option<Box<dyn InputObserverRead>>,
    pending: Vec<u8>,
    keys: BTreeMap<u16, KeyState>,
    relative: BTreeMap<u16, RelativeState>,
    failure: Option<String>,
    #[cfg(test)]
    immediate: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitOutcome {
    Matched,
    Unavailable,
    Deadline,
}

impl InputStateObserver {
    fn start(guest: &Guest, cancellation: InputCancellation<'_>) -> Result<Self> {
        cancellation.ensure_running("before the guest input observer started")?;
        let command = format!(
            "sudo -- python3 -u -c {}",
            shell_quote(INPUT_STATE_OBSERVER_SOURCE)
        );
        let error_log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(guest.work.join("input-state-observer.log"))
            .context("open the retained guest input-observer log")?;
        let mut invocation = guest.ssh_invocation(&command);
        let mut child = invocation
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(error_log))
            .spawn()
            .context("start the guest input-state observer")?;
        let stdout = child
            .stdout
            .take()
            .context("the guest input-state observer has no output stream")?;
        set_nonblocking(&stdout)?;
        let mut observer = Self {
            process: Some(child),
            reader: Some(Box::new(stdout)),
            pending: Vec::new(),
            keys: BTreeMap::new(),
            relative: BTreeMap::new(),
            failure: None,
            #[cfg(test)]
            immediate: false,
        };
        observer.initialize(cancellation)?;
        Ok(observer)
    }

    fn initialize(&mut self, cancellation: InputCancellation<'_>) -> Result<()> {
        let deadline = GUEST_INPUT_OBSERVER_START.deadline(INPUT_OBSERVER_START_TIMEOUT);
        let key_codes = acknowledged_key_codes();
        loop {
            cancellation.ensure_running("while the guest input observer was starting")?;
            self.pump()?;
            if key_codes.iter().all(|code| self.keys.contains_key(code))
                && [REL_HWHEEL, REL_WHEEL]
                    .iter()
                    .all(|code| self.relative.contains_key(code))
            {
                return Ok(());
            }
            ensure!(
                !GUEST_INPUT_OBSERVER_START.expired(deadline),
                "the guest input-state observer did not initialize within {} seconds",
                INPUT_OBSERVER_START_TIMEOUT.as_secs()
            );
            self.await_output(&GUEST_INPUT_OBSERVER_START.until(
                deadline.min(GUEST_INPUT_OBSERVER_START.now() + INPUT_OBSERVER_POLL_INTERVAL),
            ));
        }
    }

    /// Waits until the guest observer says more, or `bound` passes. A bound
    /// a caller gives is its look interval for a cancellation, which is a
    /// flag that announces nothing.
    fn await_output(&self, bound: &impl seeddesk_wait::Bound) {
        if let Some(reader) = &self.reader {
            let _ = seeddesk_wait::ready(reader.as_fd(), seeddesk_wait::Interest::Readable, bound);
        } else {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt with no observer there is no output to wait on, and the
            // caller's cancellation is a flag that announces nothing
            let _ = seeddesk_wait::pause(bound);
        }
    }

    fn healthy(&mut self) -> bool {
        if self.failure.is_some() {
            return false;
        }
        #[cfg(test)]
        if self.immediate {
            return true;
        }
        if self.pump().is_err() {
            return false;
        }
        self.reader.is_some()
    }

    fn pump(&mut self) -> Result<()> {
        if let Some(failure) = &self.failure {
            bail!("{failure}");
        }
        #[cfg(test)]
        if self.immediate {
            return Ok(());
        }
        let mut buffer = [0_u8; 4096];
        loop {
            let read = self
                .reader
                .as_mut()
                .context("the guest input-state observer is not running")?
                .read(&mut buffer);
            match read {
                Ok(0) => {
                    let status = self
                        .process
                        .as_mut()
                        .and_then(|process| process.try_wait().ok().flatten());
                    let detail = status.map_or_else(
                        || "the guest input-state observer closed its channel".to_owned(),
                        |status| {
                            format!("the guest input-state observer exited with status {status}")
                        },
                    );
                    return self.fail(detail);
                }
                Ok(read) => {
                    self.pending.extend_from_slice(&buffer[..read]);
                    if self.pending.len() > MAX_INPUT_OBSERVER_RECORD_BYTES * 128 {
                        return self.fail(
                            "the guest input-state observer exceeded its bounded buffer".to_owned(),
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return self.fail(format!("read the guest input-state observer: {error}"));
                }
            }
        }
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut record = self.pending.drain(..=end).collect::<Vec<_>>();
            let _ = record.pop();
            ensure!(
                !record.is_empty() && record.len() <= MAX_INPUT_OBSERVER_RECORD_BYTES,
                "the guest input-state observer returned an invalid record length"
            );
            if let Err(error) = self.record(&record) {
                if let Some(failure) = &self.failure {
                    bail!("{failure}");
                }
                return self.fail(format!(
                    "the guest input-state observer returned an invalid record: {error:#}"
                ));
            }
        }
        if let Some(process) = self.process.as_mut() {
            if let Some(status) = process
                .try_wait()
                .context("check the guest input-state observer")?
            {
                return self.fail(format!(
                    "the guest input-state observer exited with status {status}"
                ));
            }
        }
        Ok(())
    }

    fn record(&mut self, bytes: &[u8]) -> Result<()> {
        let record: Value =
            serde_json::from_slice(bytes).context("decode a guest input-state observation")?;
        if record == json!({"observer_failed": {"reason": "kernel_overflow"}}) {
            self.keys.clear();
            self.relative.clear();
            self.pending.clear();
            return self.fail("kernel input events were lost".to_owned());
        }
        if let Some(failure) = &self.failure {
            bail!("{failure}");
        }
        // Validate and tolerate the shared observer's unaddressed USB mouse motion and USB tablet
        // `absolute` position fields (used by the acceptance harness) rather than forking the
        // observer contract.
        if let Some(absolute) = record.get("absolute") {
            let available = absolute
                .get("available")
                .and_then(Value::as_bool)
                .context("an absolute-pointer observation has no availability")?;
            let mut position = [0_i64; 2];
            for (value, axis) in position.iter_mut().zip(["x", "y"]) {
                *value = absolute
                    .get(axis)
                    .and_then(Value::as_i64)
                    .context("an absolute-pointer observation has no axis value")?;
                ensure!(
                    (0..=32767).contains(value),
                    "an absolute-pointer observation is outside the tablet's range"
                );
            }
            ensure!(
                available || position == [0, 0],
                "an unavailable absolute-pointer observation carried a position"
            );
            return Ok(());
        }
        if let Some(relative) = record.get("relative") {
            let available = relative
                .get("available")
                .and_then(Value::as_bool)
                .context("a raw relative-input observation has no availability")?;
            let dx = relative
                .get("dx")
                .and_then(Value::as_i64)
                .context("a raw relative-input observation has no x delta")?;
            let dy = relative
                .get("dy")
                .and_then(Value::as_i64)
                .context("a raw relative-input observation has no y delta")?;
            ensure!(
                available || (dx == 0 && dy == 0),
                "an unavailable raw relative-input observation carried movement"
            );
            return Ok(());
        }
        let code = record
            .get("code")
            .and_then(Value::as_u64)
            .and_then(|code| u16::try_from(code).ok())
            .context("a guest input-state observation has no valid code")?;
        let available = record
            .get("available")
            .and_then(Value::as_bool)
            .context("a guest input-state observation has no availability")?;
        match (
            record.get("held").and_then(Value::as_bool),
            record.get("sequence").and_then(Value::as_u64),
            record.get("value").and_then(Value::as_i64),
        ) {
            (Some(held), None, None) if acknowledged_key_codes().contains(&code) => {
                self.keys.insert(code, KeyState { available, held });
            }
            (None, Some(sequence), Some(value)) if [REL_HWHEEL, REL_WHEEL].contains(&code) => {
                self.relative.insert(
                    code,
                    RelativeState {
                        available,
                        sequence,
                        value,
                    },
                );
            }
            _ => bail!("the guest input-state observer returned an invalid record"),
        }
        Ok(())
    }

    fn fail<T>(&mut self, detail: String) -> Result<T> {
        self.failure = Some(detail.clone());
        bail!("{detail}")
    }

    fn wait_key(
        &mut self,
        code: u16,
        held: bool,
        deadline: Instant,
        cancellation: InputCancellation<'_>,
    ) -> Result<WaitOutcome> {
        loop {
            cancellation.ensure_running("while guest keyboard delivery was being confirmed")?;
            self.pump()?;
            if let Some(state) = self.keys.get(&code) {
                if !state.available {
                    return Ok(WaitOutcome::Unavailable);
                }
                if state.held == held {
                    return Ok(WaitOutcome::Matched);
                }
            }
            if GUEST_INPUT_STATE.expired(deadline) {
                return Ok(WaitOutcome::Deadline);
            }
            // Output wakes this at once; the cancellation is a flag, looked
            // at again after the poll interval of real time.
            self.await_output(&seeddesk_wait::Once::after(
                GUEST_INPUT_STATE
                    .remaining(deadline)
                    .min(INPUT_OBSERVER_POLL_INTERVAL),
            ));
        }
    }

    fn relative_cursor(&mut self, code: u16) -> Result<Option<(bool, u64)>> {
        self.pump()?;
        Ok(self
            .relative
            .get(&code)
            .map(|state| (state.available, state.sequence)))
    }

    fn wait_relative(
        &mut self,
        code: u16,
        after: u64,
        deadline: Instant,
        cancellation: InputCancellation<'_>,
    ) -> Result<WaitOutcome> {
        loop {
            cancellation.ensure_running("while guest wheel delivery was being confirmed")?;
            self.pump()?;
            if let Some(state) = self.relative.get(&code) {
                if !state.available {
                    return Ok(WaitOutcome::Unavailable);
                }
                if state.sequence > after && state.value != 0 {
                    return Ok(WaitOutcome::Matched);
                }
            }
            if GUEST_INPUT_STATE.expired(deadline) {
                return Ok(WaitOutcome::Deadline);
            }
            // Output wakes this at once; the cancellation is a flag, looked
            // at again after the poll interval of real time.
            self.await_output(&seeddesk_wait::Once::after(
                GUEST_INPUT_STATE
                    .remaining(deadline)
                    .min(INPUT_OBSERVER_POLL_INTERVAL),
            ));
        }
    }

    fn stop(&mut self) {
        self.reader = None;
        if let Some(mut process) = self.process.take() {
            if process.try_wait().ok().flatten().is_none() {
                let _ = process.kill();
            }
            let _ = process.wait();
        }
    }

    #[cfg(test)]
    pub(in crate::vm_controller) fn immediate() -> Self {
        let keys = acknowledged_key_codes()
            .into_iter()
            .map(|code| {
                (
                    code,
                    KeyState {
                        available: true,
                        held: false,
                    },
                )
            })
            .collect();
        let relative = [REL_HWHEEL, REL_WHEEL]
            .into_iter()
            .map(|code| {
                (
                    code,
                    RelativeState {
                        available: true,
                        sequence: 0,
                        value: 0,
                    },
                )
            })
            .collect();
        Self {
            process: None,
            reader: None,
            pending: Vec::new(),
            keys,
            relative,
            failure: None,
            immediate: true,
        }
    }

    #[cfg(test)]
    pub(in crate::vm_controller) fn from_stream(
        stream: std::os::unix::net::UnixStream,
    ) -> Result<Self> {
        set_nonblocking(&stream)?;
        Ok(Self {
            process: None,
            reader: Some(Box::new(stream)),
            pending: Vec::new(),
            keys: BTreeMap::new(),
            relative: BTreeMap::new(),
            failure: None,
            immediate: false,
        })
    }

    #[cfg(test)]
    fn observe_test_events(&mut self, events: &Value) {
        if !self.immediate {
            return;
        }
        let Some(events) = events.as_array() else {
            return;
        };
        for event in events {
            let Some(kind) = event.get("type").and_then(Value::as_str) else {
                continue;
            };
            let data = &event["data"];
            match kind {
                "key" => {
                    let Some(qcode) = data["key"]["data"].as_str() else {
                        continue;
                    };
                    let Some(code) = qcode_evdev_code(qcode) else {
                        continue;
                    };
                    let Some(held) = data["down"].as_bool() else {
                        continue;
                    };
                    self.keys.insert(
                        code,
                        KeyState {
                            available: true,
                            held,
                        },
                    );
                }
                "btn" => {
                    let Some(button) = data["button"].as_str() else {
                        continue;
                    };
                    let Some(held) = data["down"].as_bool() else {
                        continue;
                    };
                    if let Some(code) = pointer_button_code_name(button) {
                        self.keys.insert(
                            code,
                            KeyState {
                                available: true,
                                held,
                            },
                        );
                    } else if held {
                        let code = if matches!(button, "wheel-left" | "wheel-right") {
                            REL_HWHEEL
                        } else {
                            REL_WHEEL
                        };
                        if let Some(state) = self.relative.get_mut(&code) {
                            state.sequence = state.sequence.saturating_add(1);
                            state.value = 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Drop for InputStateObserver {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_nonblocking(stream: &impl AsRawFd) -> Result<()> {
    let descriptor = stream.as_raw_fd();
    // SAFETY: `descriptor` belongs to the live stream borrowed above. F_GETFL
    // reads its flags, and F_SETFL changes only those flags while preserving
    // every existing bit.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error())
            .context("read the guest input-state observer stream flags");
    }
    // SAFETY: the descriptor remains live for this call and `flags` is the
    // kernel-returned flag word for this same open file description.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error())
            .context("make the guest input-state observer stream nonblocking");
    }
    Ok(())
}

fn acknowledged_key_codes() -> Vec<u16> {
    ACKNOWLEDGED_QCODES
        .iter()
        .map(|(_, code)| *code)
        .chain(ACKNOWLEDGED_POINTER_BUTTON_CODES.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(super) fn qcode_evdev_code(qcode: &str) -> Option<u16> {
    ACKNOWLEDGED_QCODES
        .iter()
        .find(|(candidate, _)| *candidate == qcode)
        .map(|(_, code)| *code)
}

fn pointer_button_code(button: VmPointerButton) -> u16 {
    match button {
        VmPointerButton::Left => 0x110,
        VmPointerButton::Right => 0x111,
        VmPointerButton::Middle => 0x112,
    }
}

#[cfg(test)]
fn pointer_button_code_name(button: &str) -> Option<u16> {
    match button {
        "left" => Some(0x110),
        "right" => Some(0x111),
        "middle" => Some(0x112),
        _ => None,
    }
}

impl Guest {
    pub(super) fn ensure_input_observer(
        &mut self,
        cancellation: InputCancellation<'_>,
    ) -> Result<()> {
        let healthy = self
            .input_state_observer
            .as_mut()
            .is_some_and(InputStateObserver::healthy);
        if healthy {
            return Ok(());
        }
        self.stop_input_observer();
        self.input_state_observer = Some(InputStateObserver::start(self, cancellation)?);
        Ok(())
    }

    pub(super) fn stop_input_observer(&mut self) {
        if let Some(mut observer) = self.input_state_observer.take() {
            observer.stop();
        }
    }

    fn send_observed_input(
        &mut self,
        events: Value,
        delivery: &mut InputDelivery,
        action: &str,
    ) -> Result<()> {
        if let Err(error) = self.send_input(events.clone()) {
            return Err(delivery.failure(
                "transport",
                false,
                false,
                format!("QEMU did not acknowledge accepting {action}: {error:#}"),
            ));
        }
        delivery.transport_operations_accepted =
            delivery.transport_operations_accepted.saturating_add(1);
        #[cfg(test)]
        if let Some(observer) = self.input_state_observer.as_mut() {
            observer.observe_test_events(&events);
        }
        Ok(())
    }

    pub(super) fn acknowledge_key_states(
        &mut self,
        transitions: &[(&str, bool)],
        cancellation: InputCancellation<'_>,
        delivery: &mut InputDelivery,
    ) -> Result<()> {
        if transitions.is_empty() {
            return Ok(());
        }
        cancellation
            .ensure_running("before a keyboard transition")
            .map_err(|error| delivery.cancelled(error))?;
        self.ensure_input_observer(cancellation).map_err(|error| {
            delivery.failure(
                "guest_observer",
                false,
                false,
                format!("the guest keyboard observer was unavailable: {error:#}"),
            )
        })?;
        for (qcode, _held) in transitions {
            ensure!(
                qcode_evdev_code(qcode).is_some(),
                "the guest input observer has no evdev position for {qcode}"
            );
            // Record held key before QMP send so cleanup releases it even if reply fails.
            self.held_keys.insert((*qcode).to_owned());
        }
        let events = transitions
            .iter()
            .map(|(qcode, held)| {
                json!({"type": "key", "data": {
                    "down": held,
                    "key": {"type": "qcode", "data": qcode},
                }})
            })
            .collect::<Vec<_>>();
        self.send_observed_input(
            Value::Array(events),
            delivery,
            "the physical keyboard transition",
        )?;
        if transitions.iter().any(|(_, held)| !held) {
            delivery.transport_release_operations_accepted = delivery
                .transport_release_operations_accepted
                .saturating_add(1);
        }
        let deadline = GUEST_INPUT_STATE.deadline(INPUT_STATE_TIMEOUT);
        for (qcode, held) in transitions {
            self.wait_for_key_state(qcode, *held, deadline, cancellation, delivery)?;
            if !held {
                self.held_keys.remove(*qcode);
            }
        }
        Ok(())
    }

    fn wait_for_key_state(
        &mut self,
        qcode: &str,
        held: bool,
        deadline: Instant,
        cancellation: InputCancellation<'_>,
        delivery: &mut InputDelivery,
    ) -> Result<()> {
        let code = qcode_evdev_code(qcode)
            .with_context(|| format!("the guest input observer has no position for {qcode}"))?;
        let state = if held { "held" } else { "released" };
        let first_deadline = deadline.min(GUEST_INPUT_STATE.deadline(INPUT_STATE_EARLY_RETRY));
        let mut outcome = self
            .input_state_observer
            .as_mut()
            .context("the guest input-state observer is not running")?
            .wait_key(code, held, first_deadline, cancellation)
            .map_err(|error| {
                delivery.failure(
                    "guest_observation",
                    true,
                    false,
                    format!(
                        "QEMU accepted {qcode} {state}, but its guest observation failed: {error:#}"
                    ),
                )
            })?;
        let mut attempts = 1_u32;
        if outcome == WaitOutcome::Deadline && !GUEST_INPUT_STATE.expired(deadline) {
            cancellation
                .ensure_running("before a keyboard state was resubmitted")
                .map_err(|error| delivery.cancelled(error))?;
            attempts += 1;
            self.send_observed_input(
                json!([{"type": "key", "data": {
                    "down": held,
                    "key": {"type": "qcode", "data": qcode},
                }}]),
                delivery,
                &format!("the idempotent {qcode} {state} resubmission"),
            )?;
            if !held {
                delivery.transport_release_operations_accepted = delivery
                    .transport_release_operations_accepted
                    .saturating_add(1);
            }
            outcome = self
                .input_state_observer
                .as_mut()
                .context("the guest input-state observer is not running")?
                .wait_key(code, held, deadline, cancellation)
                .map_err(|error| {
                    delivery.failure(
                        "guest_observation",
                        true,
                        false,
                        format!(
                            "QEMU accepted {qcode} {state}, but its guest observation failed: {error:#}"
                        ),
                    )
                })?;
        }
        match outcome {
            WaitOutcome::Matched => {
                delivery.guest_boundaries_observed =
                    delivery.guest_boundaries_observed.saturating_add(1);
                if !held {
                    delivery.releases_observed = delivery.releases_observed.saturating_add(1);
                }
                Ok(())
            }
            WaitOutcome::Unavailable => Err(delivery.failure(
                "guest_observation",
                true,
                false,
                format!(
                    "QEMU accepted {qcode} {state}, but the guest exposes no keyboard advertising that position"
                ),
            )),
            WaitOutcome::Deadline => Err(delivery.failure(
                "guest_observation",
                true,
                false,
                format!(
                    "QEMU accepted {qcode} {state}, but the guest kernel did not report it within {} seconds after {attempts} attempt(s)",
                    INPUT_STATE_TIMEOUT.as_secs(),
                ),
            )),
        }
    }

    pub(super) fn acknowledge_button_state(
        &mut self,
        button: VmPointerButton,
        held: bool,
        cancellation: InputCancellation<'_>,
        delivery: &mut InputDelivery,
    ) -> Result<()> {
        cancellation
            .ensure_running("before a pointer-button transition")
            .map_err(|error| delivery.cancelled(error))?;
        self.ensure_input_observer(cancellation).map_err(|error| {
            delivery.failure(
                "guest_observer",
                false,
                false,
                format!("the guest pointer-button observer was unavailable: {error:#}"),
            )
        })?;
        // Retain button in held_buttons even on release until guest confirms, so cleanup covers
        // transport loss.
        self.held_buttons.insert(button);
        let event = json!([{"type": "btn", "data": {
            "down": held,
            "button": button.qemu(),
        }}]);
        self.send_observed_input(event, delivery, "the physical pointer-button transition")?;
        if !held {
            delivery.transport_release_operations_accepted = delivery
                .transport_release_operations_accepted
                .saturating_add(1);
        }
        let deadline = GUEST_INPUT_STATE.deadline(INPUT_STATE_TIMEOUT);
        let code = pointer_button_code(button);
        let state = if held { "held" } else { "released" };
        let outcome = self
            .input_state_observer
            .as_mut()
            .context("the guest input-state observer is not running")?
            .wait_key(code, held, deadline, cancellation)
            .map_err(|error| {
                delivery.failure(
                    "guest_observation",
                    true,
                    false,
                    format!(
                        "QEMU accepted the {} button {state}, but its guest observation failed: {error:#}",
                        button.wire()
                    ),
                )
            })?;
        match outcome {
            WaitOutcome::Matched => {
                delivery.guest_boundaries_observed =
                    delivery.guest_boundaries_observed.saturating_add(1);
                if held {
                    self.held_buttons.insert(button);
                } else {
                    self.held_buttons.remove(&button);
                    delivery.releases_observed = delivery.releases_observed.saturating_add(1);
                }
                Ok(())
            }
            WaitOutcome::Unavailable => Err(delivery.failure(
                "guest_observation",
                true,
                false,
                format!(
                    "QEMU accepted the {} button {state}, but the guest exposes no pointer device advertising it",
                    button.wire()
                ),
            )),
            WaitOutcome::Deadline => Err(delivery.failure(
                "guest_observation",
                true,
                false,
                format!(
                    "QEMU accepted the {} button {state}, but the guest kernel did not report it within {} seconds",
                    button.wire(),
                    INPUT_STATE_TIMEOUT.as_secs()
                ),
            )),
        }
    }

    pub(super) fn acknowledge_wheel_action(
        &mut self,
        qemu_button: &'static str,
        horizontal: bool,
        cancellation: InputCancellation<'_>,
        delivery: &mut InputDelivery,
    ) -> Result<()> {
        cancellation
            .ensure_running("before a wheel action")
            .map_err(|error| delivery.cancelled(error))?;
        self.ensure_input_observer(cancellation).map_err(|error| {
            delivery.failure(
                "guest_observer",
                false,
                false,
                format!("the guest wheel observer was unavailable: {error:#}"),
            )
        })?;
        let code = if horizontal { REL_HWHEEL } else { REL_WHEEL };
        let cursor = self
            .input_state_observer
            .as_mut()
            .context("the guest input-state observer is not running")?
            .relative_cursor(code)
            .map_err(|error| {
                delivery.failure(
                    "guest_observer",
                    false,
                    false,
                    format!("the guest wheel observer could not be read: {error:#}"),
                )
            })?
            .ok_or_else(|| {
                delivery.failure(
                    "guest_observer",
                    false,
                    false,
                    "the guest wheel observer has no initial relative-axis state".to_owned(),
                )
            })?;
        let (available, cursor) = cursor;
        if !available {
            return Err(delivery.failure(
                "guest_observer",
                false,
                false,
                "the guest exposes no relative wheel input".to_owned(),
            ));
        }

        // Send initial release before down: wheels lack evdev state, and a prior failed release
        // would swallow this down.
        self.held_wheels.insert(qemu_button.to_owned());
        self.send_observed_input(
            json!([{"type": "btn", "data": {
                "down": false,
                "button": qemu_button,
            }}]),
            delivery,
            "the initial wheel release",
        )?;
        delivery.transport_release_operations_accepted = delivery
            .transport_release_operations_accepted
            .saturating_add(1);
        self.held_wheels.remove(qemu_button);
        cancellation
            .ensure_running("after the initial wheel release")
            .map_err(|error| delivery.cancelled(error))?;

        self.held_wheels.insert(qemu_button.to_owned());
        let down = self.send_observed_input(
            json!([{"type": "btn", "data": {
                "down": true,
                "button": qemu_button,
            }}]),
            delivery,
            "the physical wheel action",
        );
        let observation = down.and_then(|()| {
            self.input_state_observer
                .as_mut()
                .context("the guest input-state observer is not running")?
                .wait_relative(
                    code,
                    cursor,
                    GUEST_INPUT_STATE.deadline(INPUT_STATE_TIMEOUT),
                    cancellation,
                )
                .map_err(|error| {
                    delivery.failure(
                        "guest_observation",
                        true,
                        false,
                        format!(
                            "QEMU accepted the wheel action, but its guest observation failed: {error:#}"
                        ),
                    )
                })
                .and_then(|outcome| match outcome {
                    WaitOutcome::Matched => {
                        delivery.guest_boundaries_observed =
                            delivery.guest_boundaries_observed.saturating_add(1);
                        Ok(())
                    }
                    WaitOutcome::Unavailable => Err(delivery.failure(
                        "guest_observation",
                        true,
                        false,
                        "QEMU accepted the wheel action, but the guest's relative input disappeared"
                            .to_owned(),
                    )),
                    WaitOutcome::Deadline => Err(delivery.failure(
                        "guest_observation",
                        true,
                        false,
                        format!(
                            "QEMU accepted the wheel action, but the guest kernel did not report it within {} seconds",
                            INPUT_STATE_TIMEOUT.as_secs()
                        ),
                    )),
                })
        });
        // QEMU still receives the action's release separately after the
        // relative guest observation, and it remains conservatively tracked.
        let release = self.send_observed_input(
            json!([{"type": "btn", "data": {
                "down": false,
                "button": qemu_button,
            }}]),
            delivery,
            "the wheel release",
        );
        if release.is_ok() {
            delivery.transport_release_operations_accepted = delivery
                .transport_release_operations_accepted
                .saturating_add(1);
            self.held_wheels.remove(qemu_button);
        }
        match (observation, release) {
            (Err(error), _) | (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    /// Release everything this worker may have left down and observe every
    /// stateful release. Cleanup deliberately ignores call cancellation.
    pub(super) fn release_all_input(&mut self) -> Result<()> {
        if self.held_keys.is_empty() && self.held_buttons.is_empty() && self.held_wheels.is_empty()
        {
            return Ok(());
        }
        let keys = self.held_keys.iter().cloned().collect::<Vec<_>>();
        let key_transitions = keys
            .iter()
            .map(|key| (key.as_str(), false))
            .collect::<Vec<_>>();
        let buttons = self.held_buttons.iter().copied().collect::<Vec<_>>();
        let wheels = self.held_wheels.iter().cloned().collect::<Vec<_>>();
        let mut delivery = InputDelivery::default();
        let key_result =
            self.acknowledge_key_states(&key_transitions, InputCancellation::None, &mut delivery);
        let mut button_error = None;
        for button in buttons {
            if let Err(error) =
                self.acknowledge_button_state(button, false, InputCancellation::None, &mut delivery)
            {
                button_error = Some(error);
            }
        }
        let mut wheel_error = None;
        for wheel in wheels {
            let result = self.send_observed_input(
                json!([{"type": "btn", "data": {
                    "down": false,
                    "button": wheel.as_str(),
                }}]),
                &mut delivery,
                "a held wheel release",
            );
            if result.is_ok() {
                delivery.transport_release_operations_accepted = delivery
                    .transport_release_operations_accepted
                    .saturating_add(1);
                self.held_wheels.remove(&wheel);
            } else {
                wheel_error = result.err();
            }
        }
        match (key_result.err(), button_error, wheel_error) {
            (None, None, None) => Ok(()),
            (key, button, wheel) => {
                let details = [key, button, wheel]
                    .into_iter()
                    .flatten()
                    .map(|error| format!("{error:#}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                bail!("{details}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn kernel_overflow_invalidates_samples_and_fails_every_wait() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let mut observer = InputStateObserver::from_stream(reader).unwrap();
        observer
            .record(br#"{"code":29,"available":true,"held":true}"#)
            .unwrap();
        observer
            .record(br#"{"code":8,"available":true,"sequence":1,"value":1}"#)
            .unwrap();
        let error = observer
            .record(br#"{"observer_failed":{"reason":"kernel_overflow"}}"#)
            .unwrap_err();
        assert_eq!(error.to_string(), "kernel input events were lost");
        assert!(observer.keys.is_empty());
        assert!(observer.relative.is_empty());
        let deadline = seeddesk_test_seal::hang_guard::now();
        assert_eq!(
            observer
                .wait_key(29, true, deadline, InputCancellation::None)
                .unwrap_err()
                .to_string(),
            "kernel input events were lost"
        );
        assert!(observer.relative_cursor(8).is_err());
        assert!(observer
            .record(br#"{"code":29,"available":true,"held":true}"#)
            .is_err());
        assert!(observer.keys.is_empty());
    }

    #[test]
    fn side_button_observations_do_not_abort_guest_initialization() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let mut observer = InputStateObserver::from_stream(reader).unwrap();
        // The observer publishes this level even when the guest has no side
        // button. Both availability states must be understood at startup.
        for (available, held) in [(false, false), (true, false), (true, true), (true, false)] {
            observer
                .record(
                    &serde_json::to_vec(&json!({
                        "code": 0x113, "available": available, "held": held,
                    }))
                    .unwrap(),
                )
                .unwrap();
            let state = observer.keys.get(&0x113).unwrap();
            assert_eq!((state.available, state.held), (available, held));
        }
        // Recognising a declared extra button must not admit arbitrary codes
        // or confuse button levels with relative-axis records.
        for invalid in [
            json!({"code": 0x114, "available": true, "held": false}),
            json!({"code": 0x113, "available": true, "sequence": 1, "value": 1}),
        ] {
            assert!(observer
                .record(&serde_json::to_vec(&invalid).unwrap())
                .is_err());
        }
    }

    #[test]
    fn additive_edge_diagnostics_preserve_level_wheel_and_motion_records() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let mut observer = InputStateObserver::from_stream(reader).unwrap();
        let mut send = |record: Value| {
            let encoded = serde_json::to_vec(&record).unwrap();
            assert!(encoded.len() < MAX_INPUT_OBSERVER_RECORD_BYTES);
            writer.write_all(&encoded).unwrap();
            writer.write_all(b"\n").unwrap();
        };
        send(json!({"code":272,"available":true,"held":false}));
        send(json!({"code":8,"available":true,"sequence":0,"value":0}));
        send(json!({"relative":{"available":true,"dx":0,"dy":0}}));
        observer.pump().unwrap();
        assert_eq!(
            observer.relative_cursor(REL_WHEEL).unwrap(),
            Some((true, 0))
        );

        // Diagnostic edge values describe an event; the existing aggregate
        // level and wheel fields remain the reader's confirmation authority.
        for (sequence, device_class, value, held) in [
            (1, "usb_relative", 1, true),
            (2, "other", 2, true),
            (3, "tablet", 0, false),
        ] {
            send(json!({
                "code":272,"available":true,"held":held,
                "edge":{
                    "sequence":sequence,"device_class":device_class,
                    "type":1,"code":272,"value":value,
                    "kernel_realtime_ns":1_800_000_000_000_000_000_u64,
                    "observer_monotonic_ns":123_000_000_000_u64,
                    "observer_realtime_ns":1_800_000_000_000_000_200_u64,
                },
            }));
            assert_eq!(
                observer
                    .wait_key(272, held, GUEST_INPUT_STATE.now(), InputCancellation::None)
                    .unwrap(),
                WaitOutcome::Matched
            );
            assert_eq!(observer.keys.len(), 1);
        }

        send(json!({
            "code":8,"available":true,"sequence":1,"value":-1,
            "edge":{
                "sequence":4,"device_class":"usb_relative",
                "type":2,"code":8,"value":-1,
                "kernel_realtime_ns":1_800_000_000_000_000_000_u64,
                "observer_monotonic_ns":123_000_000_000_u64,
                "observer_realtime_ns":1_800_000_000_000_000_200_u64,
            },
        }));
        send(json!({
            "relative":{"available":true,"dx":7,"dy":-3},
            "edge":{
                "sequence":5,"device_class":"usb_relative",
                "type":2,"code":0,"value":7,
                "kernel_realtime_ns":1_800_000_000_000_000_000_u64,
                "observer_monotonic_ns":123_000_000_000_u64,
                "observer_realtime_ns":1_800_000_000_000_000_200_u64,
            },
        }));
        assert_eq!(
            observer
                .wait_relative(
                    REL_WHEEL,
                    0,
                    GUEST_INPUT_STATE.now(),
                    InputCancellation::None
                )
                .unwrap(),
            WaitOutcome::Matched
        );
        assert_eq!(
            observer.relative_cursor(REL_WHEEL).unwrap(),
            Some((true, 1))
        );
        assert!(!observer.keys.get(&272).unwrap().held);
        assert_eq!(observer.relative.len(), 1);
        assert!(observer.healthy());
    }

    #[test]
    fn the_observer_distinguishes_level_state_from_relative_event_sequences() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let mut observer = InputStateObserver::from_stream(reader).unwrap();
        writeln!(
            writer,
            r#"{{"relative":{{"available":true,"dx":7,"dy":-3}}}}"#
        )
        .unwrap();
        writeln!(writer, r#"{{"code":29,"available":true,"held":false}}"#).unwrap();
        writeln!(
            writer,
            r#"{{"code":8,"available":true,"sequence":0,"value":0}}"#
        )
        .unwrap();
        observer.pump().unwrap();

        assert_eq!(
            observer
                .wait_key(29, false, GUEST_INPUT_STATE.now(), InputCancellation::None,)
                .unwrap(),
            WaitOutcome::Matched
        );
        assert_eq!(
            observer.relative_cursor(REL_WHEEL).unwrap(),
            Some((true, 0))
        );

        writeln!(
            writer,
            r#"{{"code":8,"available":true,"sequence":1,"value":-1}}"#
        )
        .unwrap();
        assert_eq!(
            observer
                .wait_relative(
                    REL_WHEEL,
                    0,
                    GUEST_INPUT_STATE.deadline(Duration::from_secs(1)),
                    InputCancellation::None,
                )
                .unwrap(),
            WaitOutcome::Matched
        );
    }

    #[test]
    fn the_shared_tablet_position_record_is_accepted_and_a_malformed_one_refused() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let mut observer = InputStateObserver::from_stream(reader).unwrap();
        writeln!(
            writer,
            r#"{{"absolute":{{"available":true,"x":16383,"y":120}}}}"#
        )
        .unwrap();
        writeln!(
            writer,
            r#"{{"absolute":{{"available":false,"x":0,"y":0}}}}"#
        )
        .unwrap();
        writeln!(writer, r#"{{"code":29,"available":true,"held":false}}"#).unwrap();
        observer.pump().unwrap();
        assert_eq!(
            observer
                .wait_key(29, false, GUEST_INPUT_STATE.now(), InputCancellation::None)
                .unwrap(),
            WaitOutcome::Matched
        );
        for malformed in [
            json!({"absolute": {"available": true, "x": 40000, "y": 0}}),
            json!({"absolute": {"available": false, "x": 3, "y": 0}}),
            json!({"absolute": {"available": true, "x": 1}}),
        ] {
            assert!(
                observer
                    .record(&serde_json::to_vec(&malformed).unwrap())
                    .is_err(),
                "{malformed} was accepted"
            );
        }
    }

    #[test]
    fn transport_and_guest_observation_are_distinct_failure_facts() {
        let delivery = InputDelivery {
            transport_operations_accepted: 2,
            transport_release_operations_accepted: 1,
            guest_boundaries_observed: 1,
            releases_observed: 1,
        };
        let error = delivery.failure(
            "guest_observation",
            true,
            false,
            "QEMU accepted a press, but Linux did not report it".to_owned(),
        );
        let fields = input_delivery_failure(&error).unwrap();
        assert_eq!(fields["transport"]["accepted"], json!(true));
        assert_eq!(fields["guest_observation"]["observed"], json!(false));
        assert_eq!(fields["failed_at"], json!("guest_observation"));
    }
}
