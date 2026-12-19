use super::*;

// Status buttons are navigation-only (never mutate settings directly). All layout, drawing,
// picking, and presses read one per-request StatusReadings snapshot to prevent mid-frame
// layout/draw mismatches.

/// Variant order defines left-to-right bar layout so Display stays beside the clock and Network at
/// the far end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SystemButton {
    Network,
    Bluetooth,
    Audio,
    Microphone,
    Keyboard,
    Battery,
    Displays,
}

impl SystemButton {
    pub(super) const ALL: [Self; 7] = [
        Self::Network,
        Self::Bluetooth,
        Self::Audio,
        Self::Microphone,
        Self::Keyboard,
        Self::Battery,
        Self::Displays,
    ];

    /// The room this button reserves, which never depends on what it currently
    /// reads. A volume that changes, a layout that becomes `US`, a microphone
    /// that starts recording: none of them may move the button beside it.
    pub(super) fn width(self) -> i32 {
        match self {
            Self::Keyboard => keyboard_button_width(),
            Self::Battery => battery_button_width(),
            _ => tray_item_width(),
        }
    }

    /// The same room measured along a bar on `edge`. A column keeps every
    /// button on one pitch and writes the battery's charge under its mark.
    pub(super) fn length(self, edge: BarEdge) -> i32 {
        match self {
            _ if !edge.is_side() => self.width(),
            Self::Battery => tray_item_width() + detail_font().line_height,
            _ => tray_item_width(),
        }
    }
}

/// Derived once per request on ShellOutput so all bars agree on width. Only bluetooth and battery
/// are hidden when absent; other categories stay visible even when no backend service responds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StatusPresence {
    pub(super) network: bool,
    pub(super) bluetooth: bool,
    pub(super) audio: bool,
    pub(super) microphone: bool,
    pub(super) keyboard: bool,
    pub(super) battery: bool,
    pub(super) displays: bool,
}

impl Default for StatusPresence {
    fn default() -> Self {
        Self {
            network: true,
            bluetooth: false,
            audio: true,
            microphone: true,
            keyboard: true,
            battery: false,
            displays: true,
        }
    }
}

impl StatusPresence {
    pub(super) fn holds(self, button: SystemButton) -> bool {
        match button {
            SystemButton::Network => self.network,
            SystemButton::Bluetooth => self.bluetooth,
            SystemButton::Audio => self.audio,
            SystemButton::Microphone => self.microphone,
            SystemButton::Keyboard => self.keyboard,
            SystemButton::Battery => self.battery,
            SystemButton::Displays => self.displays,
        }
    }

    pub(super) fn buttons(self) -> Vec<SystemButton> {
        SystemButton::ALL
            .into_iter()
            .filter(|button| self.holds(*button))
            .collect()
    }

    pub(super) fn group_length(self, edge: BarEdge) -> Option<i32> {
        let buttons = self.buttons();
        if buttons.is_empty() {
            return None;
        }
        Some(
            buttons
                .iter()
                .map(|button| button.length(edge))
                .sum::<i32>(),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BatteryReading {
    pub(super) percent: Option<u8>,
    pub(super) charging: bool,
    /// Whether the machine is running off its battery, as far as the host
    /// says. `None` is a host that has not said.
    pub(super) on_battery: Option<bool>,
}

/// Single combined keyboard indicator: an active input method replaces the layout reading here
/// rather than adding a second indicator to the bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TypingMethod {
    /// The short label the bar shows: `DE`, `US`, or an input method's own
    /// short name.
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) input_method: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct StatusReadings {
    pub(super) network: crate::system_status::NetworkStatus,
    pub(super) bluetooth: crate::system_status::BluetoothStatus,
    pub(super) output: crate::sound::DefaultOutput,
    pub(super) input: crate::sound::DefaultInput,
    pub(super) activity: crate::sound::CaptureActivity,
    pub(super) graph: crate::camera::MicrophoneUse,
    pub(super) graph_unseen: bool,
    pub(super) microphone_open: bool,
    pub(super) microphone_unchecked: bool,
    pub(super) microphone: Option<MicrophoneDot>,
    pub(super) typing: TypingMethod,
    pub(super) battery: Option<BatteryReading>,
    pub(super) presence: StatusPresence,
}

#[derive(Default)]
struct StatusCache {
    readings: StatusReadings,
    /// Whether anything has been read yet. Before the first request there is
    /// no machine to describe and no group to reserve room for.
    read: bool,
    /// When the bar's own targets stop being newly placed, after a hardware
    /// category appeared or disappeared and moved everything left of it.
    ready: Option<Instant>,
    /// Until when remembered sound-server recording evidence keeps the red
    /// microphone dot lit.
    recording_until: Option<Instant>,
    /// Until when remembered sound-server unsure evidence keeps the amber
    /// microphone dot lit.
    unsure_until: Option<Instant>,
    /// Until when a recently reported sound-card microphone opening keeps
    /// `microphone_open` set.
    microphone_open_until: Option<Instant>,
    menu_presence: Option<StatusPresence>,
}

thread_local! {
    static STATUS: RefCell<StatusCache> = RefCell::new(StatusCache::default());
}

/// Captures all status readings once before request handling (alongside refresh_locale) so layout
/// and drawing cannot observe mismatched service responses.
pub(super) fn refresh_status(state: &DesktopState) -> Option<(StatusPresence, StatusPresence)> {
    adopt_status_readings(state, read_status(state))
}

pub(super) fn adopt_status_readings(
    state: &DesktopState,
    readings: StatusReadings,
) -> Option<(StatusPresence, StatusPresence)> {
    let protected = STATUS.with(|cache| cache.borrow().read)
        && open_status_menu(state).is_some_and(|(_, layout)| {
            layout.panel.contains(state.pointer)
                || SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_some())
        });
    STATUS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let old = cache.menu_presence.unwrap_or(cache.readings.presence);
        let next = if status_menu_state(state).is_some() && protected {
            old
        } else {
            readings.presence
        };
        if cache.read && cache.readings.presence != readings.presence {
            cache.ready = Some(keyboard_now() + BAR_SETTLE);
            if !protected {
                SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
            }
            BAR_BUTTON_PRESS.with(|press| *press.borrow_mut() = None);
        }
        cache.menu_presence = status_menu_state(state).map(|_| next);
        cache.readings = readings;
        let verified = cache.read;
        cache.read = true;
        (verified && old != next).then_some((old, next))
    })
}

pub(super) fn reconcile_status_selection(
    state: &mut DesktopState,
    change: Option<(StatusPresence, StatusPresence)>,
) {
    let Some((old, new)) = change else {
        return;
    };
    update_generation_state(state, |generation| {
        if let Some(menu) = generation.status_menu.as_mut() {
            menu.selected = menu
                .selected
                .and_then(|index| old.buttons().get(index).copied())
                .and_then(|identity| new.buttons().iter().position(|button| *button == identity));
        }
    });
}

pub(super) fn apply_deferred_status_presence(state: &mut DesktopState) {
    let change = adopt_status_readings(state, status_readings());
    reconcile_status_selection(state, change);
}

pub(super) fn reset_restored_status_selection(state: &mut DesktopState) {
    STATUS.with(|cache| cache.borrow_mut().menu_presence = None);
    update_generation_state(state, |generation| {
        if let Some(menu) = generation.status_menu.as_mut() {
            menu.selected = None;
        }
    });
}

/// How long a bar whose targets have just moved stays inactive. The same
/// interval every displaced control in this desktop waits out.
pub(super) const BAR_SETTLE: Duration = Duration::from_millis(500);

/// Populates the initial status snapshot only if nothing has read it yet, preserving the
/// single-snapshot-per-request invariant for unrequested compositions.
pub(super) fn settle_first_status_reading(state: &DesktopState) {
    if !STATUS.with(|cache| cache.borrow().read) {
        let _ = refresh_status(state);
    }
}

pub(super) fn status_readings() -> StatusReadings {
    STATUS.with(|cache| cache.borrow().readings.clone())
}

pub(super) use crate::sound::MicrophoneDot;

/// How long reported sound-server recording evidence keeps the microphone dot
/// lit so even the shortest recording is visible.
const MICROPHONE_HOLD: Duration = Duration::from_secs(3);

/// How long a newly reported sound-card microphone opening keeps the amber dot
/// lit so even the shortest opening is drawn.
const MICROPHONE_OPEN_HOLD: Duration = Duration::from_secs(3);

/// Returns the held/combined microphone dot for both the bar and its fallback plate; consumers must
/// read this rather than sampling the sound server directly.
pub(super) fn status_microphone_dot() -> Option<MicrophoneDot> {
    STATUS.with(|cache| cache.borrow().readings.microphone)
}

#[cfg(test)]
pub(super) fn forget_microphone_hold() {
    STATUS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.recording_until = None;
        cache.unsure_until = None;
        cache.microphone_open_until = None;
    });
}

/// Compare only the held dot against activity.dot(), never readings.microphone; other sources
/// manage their own 3 s hold and would trigger continuous wakes.
pub(super) fn schedule_microphone_hold_wake(state: &mut DesktopState) {
    let now = keyboard_now();
    let wait = STATUS.with(|cache| {
        let cache = cache.borrow();
        let (held_dot, until) =
            if let Some(until) = cache.recording_until.filter(|&until| now < until) {
                (Some(MicrophoneDot::Recording), until)
            } else {
                let until = cache.unsure_until.filter(|&until| now < until)?;
                (Some(MicrophoneDot::Unsure), until)
            };
        (held_dot > cache.readings.activity.dot()).then(|| until.saturating_duration_since(now))
    });
    if let Some(wait) = wait {
        request_wake(
            state,
            (wait.as_micros().min(u128::from(u64::MAX)) as u64).max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
}

pub(super) fn status_presence() -> StatusPresence {
    STATUS.with(|cache| cache.borrow().readings.presence)
}

pub(super) fn status_readings_settled() -> Option<StatusReadings> {
    STATUS.with(|cache| {
        let cache = cache.borrow();
        if !cache.read || cache.menu_presence.is_some() {
            return None;
        }
        if cache
            .ready
            .and_then(|ready| ready.checked_duration_since(keyboard_now()))
            .is_some_and(|remaining| !remaining.is_zero())
        {
            return None;
        }
        Some(cache.readings.clone())
    })
}

pub(super) fn status_bar_wait() -> Option<Duration> {
    STATUS.with(|cache| {
        cache
            .borrow()
            .ready
            .and_then(|ready| ready.checked_duration_since(keyboard_now()))
            .filter(|remaining| !remaining.is_zero())
    })
}

fn graph_dot(graph: crate::camera::MicrophoneUse, graph_unseen: bool) -> Option<MicrophoneDot> {
    if graph.recording > 0 || graph.recording_recent {
        Some(MicrophoneDot::Recording)
    } else if graph.unlisted > 0 || graph.unlisted_recent || graph_unseen {
        Some(MicrophoneDot::Unsure)
    } else {
        None
    }
}

fn read_status(state: &DesktopState) -> StatusReadings {
    let system = crate::system_status::status();
    let output = crate::sound::default_output();
    let input = crate::sound::default_input();
    let seen = crate::sound::take_capture_seen();
    let activity = seen.activity;
    let (graph, camera_unavailable) = microphone_use();
    let graph_unseen = camera_unavailable && crate::sound::sound_server_on_pipewire();
    let open_microphones = crate::open_devices::take_microphones();
    let now = keyboard_now();
    let (held_dot, microphone_open_until) = STATUS.with(|cache| {
        let mut cache = cache.borrow_mut();
        match seen.evidence {
            Some(MicrophoneDot::Recording) => {
                cache.recording_until = Some(now + MICROPHONE_HOLD);
            }
            Some(MicrophoneDot::Unsure) => {
                cache.unsure_until = Some(now + MICROPHONE_HOLD);
            }
            None => {}
        }
        if open_microphones.opened {
            cache.microphone_open_until = Some(now + MICROPHONE_OPEN_HOLD);
        }
        let held_dot = if cache.recording_until.is_some_and(|until| now < until) {
            Some(MicrophoneDot::Recording)
        } else if cache.unsure_until.is_some_and(|until| now < until) {
            Some(MicrophoneDot::Unsure)
        } else {
            None
        };
        (held_dot, cache.microphone_open_until)
    });
    let microphone_open =
        open_microphones.open || microphone_open_until.is_some_and(|until| now < until);
    let microphone_unchecked = open_microphones.unchecked;
    let open_dot = (microphone_open || microphone_unchecked).then_some(MicrophoneDot::Unsure);
    let microphone = held_dot
        .max(activity.dot())
        .max(open_dot)
        .max(graph_dot(graph, graph_unseen));
    let battery = battery_reading(state);
    let typing = typing_method(state);
    // Only bluetooth and battery are omitted when absent; audio and other categories remain offered
    // even when no server responds so the button can explain and open Settings.
    let presence = StatusPresence {
        bluetooth: system.bluetooth.adapter,
        battery: battery.is_some(),
        ..StatusPresence::default()
    };
    StatusReadings {
        network: system.network,
        bluetooth: system.bluetooth,
        output,
        input,
        activity,
        graph,
        graph_unseen,
        microphone_open,
        microphone_unchecked,
        microphone,
        typing,
        battery,
        presence,
    }
}

/// Returns None for desktops and before the host reports battery state; the first host report
/// causes the battery button to appear and triggers a bar settle.
fn battery_reading(state: &DesktopState) -> Option<BatteryReading> {
    let power = &state.power;
    let exists = power.battery_percent.is_some() || power.on_battery == Some(true);
    exists.then_some(BatteryReading {
        percent: power.battery_percent,
        charging: power.charging,
        on_battery: power.on_battery,
    })
}

/// What this desktop is being typed with: the input method when one is
/// running, and the layout the seat is really holding otherwise.
pub(super) fn typing_method(state: &DesktopState) -> TypingMethod {
    if let Some(method) = generation_state(state).input_method.as_ref() {
        return TypingMethod {
            label: method.label.clone(),
            detail: method.detail.clone(),
            input_method: true,
        };
    }
    let keyboard = chosen_keyboard(state).unwrap_or_else(default_keyboard);
    let layouts: Vec<&str> = keyboard.layout.split(',').collect();
    let variants: Vec<&str> = keyboard.variant.split(',').collect();
    // The seat states which of the compiled layouts it is on. A group past the
    // end of the list is a keymap the broker compiled from something other
    // than this declaration, and the first layout is the honest fallback.
    let group = usize::try_from(state.keyboard.group).unwrap_or(0);
    let layout = layouts.get(group).or_else(|| layouts.first()).copied();
    let variant = variants.get(group).copied().unwrap_or_default();
    let Some(layout) = layout.map(str::trim).filter(|layout| !layout.is_empty()) else {
        return TypingMethod {
            // A mark rather than words: this desktop does not know what the
            // seat is typing with, and there is no sentence that fits a
            // button this size.
            label: "??".to_owned(),
            detail: ui_static("Keyboard layout unknown").to_owned(),
            input_method: false,
        };
    };
    // Omits any 'Keyboard:' prefix because tooltips and the semantic inventory prepend the button
    // name; casing matches the button label.
    let detail = if variant.trim().is_empty() {
        layout.to_uppercase()
    } else {
        format!("{} ({})", layout.to_uppercase(), variant.trim())
    };
    TypingMethod {
        label: short_layout_label(layout),
        detail,
        input_method: false,
    }
}

/// Registry layout codes are 2 chars; longer layouts truncate while >2-char input-method names are
/// rejected rather than truncated. Reserving 2 chars keeps this button aligned with neighbors (3
/// chars makes it 1.5x wider).
pub(super) const MAX_TYPING_LABEL_CHARS: usize = 2;

fn short_layout_label(layout: &str) -> String {
    layout
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(MAX_TYPING_LABEL_CHARS)
        .collect::<String>()
        .to_uppercase()
}

/// Static button name shared by hit-testing, semantic inventory, and overflow menu; must not
/// include live values or widget identity would change on every update.
pub(super) fn status_button_name(button: SystemButton) -> &'static str {
    match button {
        SystemButton::Network => ui_static("Network"),
        SystemButton::Bluetooth => ui_static("Bluetooth"),
        SystemButton::Audio => ui_static("Sound output"),
        SystemButton::Microphone => ui_static("Microphone"),
        SystemButton::Keyboard => ui_static("Keyboard"),
        SystemButton::Battery => ui_static("Battery"),
        SystemButton::Displays => ui_static("Display settings"),
    }
}

/// What this button reads right now, in one line a person can act on. It is
/// the tooltip, the overflow menu's row, and the state a semantic inventory
/// reports for the button.
pub(super) fn status_button_detail(button: SystemButton, readings: &StatusReadings) -> String {
    match button {
        SystemButton::Network => network_detail(&readings.network),
        SystemButton::Bluetooth => bluetooth_detail(&readings.bluetooth),
        SystemButton::Audio => audio_detail(&readings.output),
        SystemButton::Microphone => microphone_detail(readings),
        SystemButton::Keyboard => readings.typing.detail.clone(),
        SystemButton::Battery => battery_detail(readings.battery),
        SystemButton::Displays => ui_static("Arrange displays and power").to_owned(),
    }
}

fn network_detail(network: &crate::system_status::NetworkStatus) -> String {
    use crate::system_status::{NetworkKind, NetworkState};
    if !network.checked {
        return ui_static("Checking the network").to_owned();
    }
    if !network.service {
        return ui_static("No network service is answering").to_owned();
    }
    let place = match network.state {
        NetworkState::Unknown => return ui_static("Network state unknown").to_owned(),
        NetworkState::Off => return ui_static("Networking is switched off").to_owned(),
        NetworkState::Disconnected => {
            return if network.wireless_off {
                ui_static("Not connected. The wireless radio is off").to_owned()
            } else {
                ui_static("Not connected").to_owned()
            }
        }
        NetworkState::Connecting => ui_static("Connecting"),
        NetworkState::Connected => match network.kind {
            NetworkKind::Ethernet => ui_static("Cable"),
            NetworkKind::Wireless => ui_static("Wireless"),
            NetworkKind::Other => ui_static("Connected"),
        },
    };
    let mut line = match network.name.as_deref() {
        Some(name) => format!("{name} · {place}"),
        None => place.to_owned(),
    };
    if let Some(signal) = network.signal {
        line.push_str(&format!(" · {signal}%"));
    }
    // Only a real connectivity check may put the word internet on this bar. A
    // machine whose check is off is described exactly as far as this desktop
    // knows it, and no further.
    match network.internet {
        Some(true) => line.push_str(&format!(" · {}", ui_static("Internet reachable"))),
        Some(false) => line.push_str(&format!(" · {}", ui_static("No internet"))),
        None => {}
    }
    line
}

fn bluetooth_detail(bluetooth: &crate::system_status::BluetoothStatus) -> String {
    if !bluetooth.checked {
        return ui_static("Checking Bluetooth").to_owned();
    }
    if !bluetooth.adapter {
        return ui_static("No Bluetooth adapter").to_owned();
    }
    if !bluetooth.powered {
        return ui_static("Bluetooth is off").to_owned();
    }
    match (bluetooth.connected, bluetooth.connected_name.as_deref()) {
        (0, _) => ui_static("Bluetooth is on. Nothing connected").to_owned(),
        (1, Some(name)) => format!("{name} · {}", ui_static("connected")),
        (count, Some(name)) => format!(
            "{name} {}",
            ui_count("and {count} others", (count - 1) as u64)
        ),
        (count, None) => format!("{count} {}", ui_static("devices connected")),
    }
}

fn audio_detail(output: &crate::sound::DefaultOutput) -> String {
    if !output.checked {
        return ui_static("Checking sound").to_owned();
    }
    let Some(reading) = output.reading else {
        return if output.available {
            ui_static("No sound output").to_owned()
        } else {
            ui_static("No sound server is answering").to_owned()
        };
    };
    let state = if reading.muted {
        ui_static("Muted").to_owned()
    } else {
        format!("{}%", reading.percent)
    };
    match output.label.as_deref() {
        Some(label) => format!("{label} · {state}"),
        None => state,
    }
}

fn extra_microphone_notes(readings: &StatusReadings) -> Vec<String> {
    let mut notes = Vec::new();
    let unknown_reader = readings.microphone == Some(MicrophoneDot::Unsure)
        && (readings.graph.unlisted > 0 || readings.graph.unlisted_recent);
    if unknown_reader {
        notes.push(ui_count(
            "{count} inputs in use by an unknown program",
            readings.graph.unlisted.max(1) as u64,
        ));
    } else if readings.microphone == Some(MicrophoneDot::Unsure) && readings.microphone_open {
        notes.push(ui_static("a microphone is open, but no recording is listed").to_owned());
    }
    if readings.graph_unseen
        || (readings.microphone == Some(MicrophoneDot::Unsure) && readings.microphone_unchecked)
    {
        notes.push(ui_static("Microphone use cannot be fully checked").to_owned());
    }
    notes
}

fn early_microphone_notes(readings: &StatusReadings) -> Vec<String> {
    let mut notes = Vec::new();
    if readings.graph.recording > 0 {
        notes.push(ui_count(
            "{count} applications recording",
            readings.graph.recording as u64,
        ));
    }
    notes.extend(extra_microphone_notes(readings));
    notes
}

fn append_microphone_notes(base: &str, notes: Vec<String>) -> String {
    if notes.is_empty() {
        base.to_owned()
    } else {
        format!("{base} · {}", notes.join(", "))
    }
}

fn microphone_detail(readings: &StatusReadings) -> String {
    let input = &readings.input;
    let activity = &readings.activity;
    if activity.no_server {
        return append_microphone_notes(
            ui_static("No sound server is answering"),
            early_microphone_notes(readings),
        );
    }
    if !input.checked {
        return append_microphone_notes(
            ui_static("Checking the microphone"),
            early_microphone_notes(readings),
        );
    }
    let reading = input.muted.filter(|_| input.available);
    if !activity.known && reading.is_none() {
        return append_microphone_notes(
            ui_static("The sound server has not said whether a program is recording"),
            early_microphone_notes(readings),
        );
    }
    let Some(muted) = reading else {
        // Whether anything records does not depend on there being a default
        // input: a program can record from any input.
        return format!(
            "{} · {}",
            ui_static("No input device"),
            capture_notes(readings)
        );
    };
    let name = input
        .label
        .clone()
        .unwrap_or_else(|| ui_static("Input").to_owned());
    let mut line = if input.monitor {
        // The server's own default input is a monitor of an output. Calling
        // that a microphone would be wrong in the one direction that matters.
        format!(
            "{name} · {}",
            ui_static("recording the machine's own sound")
        )
    } else if muted {
        format!("{name} · {}", ui_static("muted"))
    } else {
        name
    };
    // Whether anything is recording is a separate question from whether the
    // default input is muted, and the two are never folded together: a muted
    // microphone can still have a program attached to it.
    line.push_str(&format!(" · {}", capture_notes(readings)));
    line
}

/// What the recording list, PipeWire's graph, and the kernel microphone check
/// say, in the words the microphone's tooltip ends with.
fn capture_notes(readings: &StatusReadings) -> String {
    let activity = &readings.activity;
    let extra_notes = extra_microphone_notes(readings);
    if !activity.known {
        let mut notes = Vec::new();
        if readings.graph.recording > 0 {
            notes.push(ui_count(
                "{count} applications recording",
                readings.graph.recording as u64,
            ));
        }
        notes.extend(extra_notes);
        if !notes.is_empty() {
            return notes.join(", ");
        }
        return ui_static("recording activity unknown").to_owned();
    }
    let mut notes = Vec::new();
    let recording = activity.microphone_running.max(readings.graph.recording);
    if recording > 0 {
        notes.push(ui_count("{count} applications recording", recording as u64));
    }
    if activity.monitor_running > 0 {
        notes.push(ui_count(
            "{count} applications recording the machine's sound",
            activity.monitor_running as u64,
        ));
    }
    let idle = activity.microphone_corked + activity.monitor_corked;
    if idle > 0 {
        notes.push(ui_count("{count} idle streams", idle as u64));
    }
    let unclassified = activity.unclassified_running + activity.unclassified_corked;
    if unclassified > 0 {
        notes.push(ui_count(
            "{count} streams on an unknown input",
            unclassified as u64,
        ));
    }
    if !extra_notes.is_empty() {
        notes.extend(extra_notes);
    } else if readings.microphone == Some(MicrophoneDot::Unsure) && unclassified == 0 {
        notes.push(ui_static("recording activity unknown").to_owned());
    }
    if notes.is_empty() {
        notes.push(ui_static("nothing is recording").to_owned());
    }
    notes.join(", ")
}

fn battery_detail(battery: Option<BatteryReading>) -> String {
    let Some(battery) = battery else {
        return ui_static("No battery").to_owned();
    };
    let charge = match battery.percent {
        Some(percent) => format!("{percent}%"),
        None => ui_static("Charge unknown").to_owned(),
    };
    if battery.charging {
        return format!("{charge} · {}", ui_static("charging"));
    }
    match battery.on_battery {
        Some(true) => format!("{charge} · {}", ui_static("on battery")),
        Some(false) => format!("{charge} · {}", ui_static("on mains power")),
        None => charge,
    }
}

pub(super) fn keyboard_button_label(readings: &StatusReadings) -> String {
    readings.typing.label.clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsPage {
    Displays,
    Color,
    Power,
}

/// Where one status button leads, stated once so the bar, the overflow menu
/// and the tests all read the same table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StatusDestination {
    Settings(SettingsPage),
    Application {
        application_id: &'static str,
        section: Option<&'static str>,
        /// Which device the section should reveal, worked out from the same
        /// readings the button drew itself from.
        device: Option<String>,
    },
}

/// Routing lives in generation state, never in the broker or privileged per-app commands; only a
/// bounded section name and an already-known device ID cross to the app.
pub(super) fn status_destination(
    button: SystemButton,
    readings: &StatusReadings,
) -> StatusDestination {
    let settings = |section, device| StatusDestination::Application {
        application_id: SETTINGS_APPLICATION_ID,
        section: Some(section),
        device,
    };
    let named = |name: &Option<Vec<u8>>| {
        name.as_deref()
            .and_then(|name| std::str::from_utf8(name).ok())
            .map(str::to_owned)
    };
    match button {
        SystemButton::Network => settings(activation::SECTION_NETWORK, None),
        SystemButton::Bluetooth => settings(activation::SECTION_BLUETOOTH, None),
        SystemButton::Audio => settings(activation::SECTION_OUTPUTS, named(&readings.output.name)),
        SystemButton::Microphone => {
            settings(activation::SECTION_INPUTS, named(&readings.input.name))
        }
        SystemButton::Keyboard => settings(activation::SECTION_KEYBOARD, None),
        SystemButton::Battery => StatusDestination::Settings(SettingsPage::Power),
        SystemButton::Displays => StatusDestination::Settings(SettingsPage::Displays),
    }
}

pub(super) fn keyboard_button_width() -> i32 {
    // Sized to the widest short label rather than the current one, so a
    // session that switches from `DE` to `US` moves nothing.
    let sample = "W".repeat(MAX_TYPING_LABEL_CHARS);
    tray_item_width().max(text_width(detail_font(), &sample) + status_label_padding() * 2)
}

pub(super) fn battery_button_width() -> i32 {
    // Room for the mark and for the widest charge a battery states. A shorter
    // reading leaves a gap rather than pulling anything sideways.
    status_icon_size()
        + status_label_gap()
        + text_width(detail_font(), "100%")
        + status_label_padding() * 2
}

pub(super) fn status_label_padding() -> i32 {
    shell_metric(|spacing| spacing.status_label_padding)
}

pub(super) fn status_label_gap() -> i32 {
    shell_metric(|spacing| spacing.status_label_gap)
}

pub(super) fn status_overflow_width() -> i32 {
    tray_item_width()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusArea {
    Group(Rect),
    Overflow(Rect),
}

impl StatusArea {
    pub(super) fn rectangle(self) -> Rect {
        match self {
            Self::Group(rectangle) | Self::Overflow(rectangle) => rectangle,
        }
    }
}

pub(super) fn status_button_rects(
    edge: BarEdge,
    group: Rect,
    presence: StatusPresence,
) -> Vec<(SystemButton, Rect)> {
    let mut start = edge.start(group);
    let mut placed = Vec::new();
    for button in presence.buttons() {
        let length = button.length(edge);
        placed.push((button, edge.span(group, start, length)));
        start += length;
    }
    placed
}

pub(super) fn status_button_at(state: &DesktopState) -> Option<(usize, SystemButton, Rect)> {
    let (index, output) = bar_at_pointer(state)?;
    let StatusArea::Group(group) = bar_status(output).status? else {
        return None;
    };
    status_button_rects(output.edge, group, output.status)
        .into_iter()
        .find(|(_, rectangle)| rectangle.contains(state.pointer))
        .map(|(button, rectangle)| (index, button, rectangle))
}

pub(super) fn status_overflow_at(state: &DesktopState) -> Option<(usize, Rect)> {
    let (index, output) = bar_at_pointer(state)?;
    match bar_status(output).status? {
        StatusArea::Overflow(rectangle) if rectangle.contains(state.pointer) => {
            Some((index, rectangle))
        }
        _ => None,
    }
}

pub(super) const STATUS_MENU_MIN_WIDTH: i32 = 220;
pub(super) const STATUS_MENU_MAX_WIDTH: i32 = 420;

pub(super) type StatusMenuItem = PanelItem<SystemButton>;
pub(super) type StatusMenuLayout = MenuPanel<SystemButton>;

/// What the overflow menu offers: the very same entries, each reading what its
/// button would have read, each opening exactly what its button would open.
/// It is a way to those programs and never a second settings window.
pub(super) fn status_menu_items(readings: &StatusReadings) -> Vec<StatusMenuItem> {
    readings
        .presence
        .buttons()
        .into_iter()
        .map(|button| PanelItem::Row {
            action: button,
            label: format!(
                "{}: {}",
                status_button_name(button),
                status_button_detail(button, readings)
            ),
        })
        .collect()
}

pub(super) fn status_menu_state(state: &DesktopState) -> Option<StatusMenu> {
    generation_state(state).status_menu
}

/// The open overflow menu with its complete layout, and the display it stands
/// on. A menu whose bar no longer carries an overflow button is a menu about
/// something that is not there, and disappears.
pub(super) fn open_status_menu(state: &DesktopState) -> Option<(usize, StatusMenuLayout)> {
    let menu = status_menu_state(state)?;
    let output = shell_outputs(state).get(menu.output).copied()?;
    if !output.shows_bar() {
        return None;
    }
    let mut readings = status_readings();
    readings.presence =
        STATUS.with(|cache| cache.borrow().menu_presence.unwrap_or(readings.presence));
    let items = status_menu_items(&readings);
    if items.is_empty() {
        return None;
    }
    hung_menu_layout(
        output,
        menu.at,
        &items,
        STATUS_MENU_MIN_WIDTH,
        STATUS_MENU_MAX_WIDTH,
    )
    .map(|layout| (menu.output, layout))
}

pub(super) fn open_status_menu_at(state: &mut DesktopState, output: usize) -> DesktopAction {
    reset_panel_scroll();
    let at = state.pointer;
    STATUS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.menu_presence = Some(cache.readings.presence);
    });
    update_generation_state(state, |generation| {
        // One thing at a time stands over a bar, exactly as every other panel
        // a bar opens.
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.warning_window = None;
        generation.notification_center = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
        generation.status_menu = Some(StatusMenu {
            output,
            at,
            selected: None,
        });
    });
    DesktopAction::None
}

pub(super) fn status_menu_lit(state: &DesktopState, layout: &StatusMenuLayout) -> Option<usize> {
    layout
        .logical_rows
        .iter()
        .position(|row| row.rectangle.contains(state.pointer))
        .or_else(|| {
            status_menu_state(state)
                .and_then(|menu| menu.selected)
                .filter(|row| *row < layout.logical_rows.len())
        })
}

pub(super) fn handle_status_menu_press(
    state: &mut DesktopState,
    layout: &StatusMenuLayout,
    button: u32,
) -> DesktopAction {
    let Some(action) = menu_row_at(layout, state.pointer)
        .map(|row| row.action)
        .filter(|_| button == PRIMARY_POINTER_BUTTON)
    else {
        return DesktopAction::None;
    };
    activate_status_menu(state, action)
}

pub(super) fn handle_status_menu_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    const TAKEN: Option<(DesktopAction, bool)> = Some((DesktopAction::None, true));
    let modifiers = key.modifiers;
    if modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    let (_, layout) = open_status_menu(state)?;
    let lit = status_menu_lit(state, &layout);
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            update_generation_state(state, |generation| generation.status_menu = None);
            TAKEN
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => match lit {
            Some(row) => Some((
                activate_status_menu(state, layout.logical_rows[row].action),
                true,
            )),
            None => TAKEN,
        },
        UP_EVDEV_CODE | DOWN_EVDEV_CODE => {
            let rows = layout.logical_rows.len();
            let downward = key.evdev_code == DOWN_EVDEV_CODE;
            let next = match (lit, downward) {
                (Some(row), true) if row + 1 == rows => 0,
                (Some(row), true) => row + 1,
                (Some(0), false) => rows - 1,
                (Some(row), false) => row - 1,
                (None, true) => 0,
                (None, false) => rows - 1,
            };
            update_generation_state(state, |generation| {
                if let Some(menu) = generation.status_menu.as_mut() {
                    menu.selected = Some(next);
                }
            });
            reveal_menu_row(state, &layout, next);
            TAKEN
        }
        _ => None,
    }
}

pub(super) fn activate_status_menu(
    state: &mut DesktopState,
    button: SystemButton,
) -> DesktopAction {
    let output = status_menu_state(state).map_or(0, |menu| menu.output);
    let showing = settings_page_showing(state);
    update_generation_state(state, |generation| generation.status_menu = None);
    activate_status_button(state, output, button, showing)
}

pub(super) fn activate_status_button(
    state: &mut DesktopState,
    output: usize,
    button: SystemButton,
    showing: Option<(usize, SettingsPage)>,
) -> DesktopAction {
    let destination = status_destination(button, &status_readings());
    match destination {
        StatusDestination::Settings(page) => {
            open_settings_page(state, output, page, showing);
            DesktopAction::None
        }
        StatusDestination::Application {
            application_id,
            section,
            device,
        } => activation::reach_application(state, application_id, section, device),
    }
}

/// Read before dispatching a press so outside-click dismissal does not make a toggle reopen the
/// panel it just closed.
pub(super) fn settings_page_showing(state: &DesktopState) -> Option<(usize, SettingsPage)> {
    let generation = generation_state(state);
    let settings = generation.settings.as_ref()?;
    Some((
        settings.output,
        if generation.power.settings_page {
            SettingsPage::Power
        } else if generation.display_color.settings_page {
            SettingsPage::Color
        } else {
            SettingsPage::Displays
        },
    ))
}

/// Opens this desktop's own Settings panel on one of its pages, or closes it
/// when that page is already the one this display is showing.
pub(super) fn open_settings_page(
    state: &mut DesktopState,
    output: usize,
    page: SettingsPage,
    showing: Option<(usize, SettingsPage)>,
) {
    // Intentional no-op when the output is too small for settings_layout: keeps the Display button
    // offered while preventing an unclosable off-screen panel.
    if !shell_outputs(state)
        .get(output)
        .copied()
        .is_some_and(|output| settings_layout(output).is_some())
    {
        return;
    }
    let showing = showing
        .filter(|(_, showing)| *showing == page)
        .map(|(output, _)| output);
    let opened = (showing != Some(output))
        .then(|| open_settings(state, output))
        .flatten();
    let on_power = matches!(page, SettingsPage::Power);
    let opening = opened.is_some();
    update_generation_state(state, |generation| {
        generation.menu_output = None;
        generation.settings = opened;
        generation.notification_center = None;
        generation.warning_window = None;
        generation.bar_menu = None;
        generation.status_menu = None;
        if opening {
            generation.power.settings_page = on_power;
            generation.display_color.settings_page = matches!(page, SettingsPage::Color);
        }
    });
}

/// Validates generation-reload state for status/feedback overlays: ensures a valid target screen,
/// desktop-valid bounded text, and non-expired bounded duration.
pub(super) fn validate_status_feedback(generation: &GenerationState) -> Result<()> {
    if let Some(method) = generation.input_method.as_ref() {
        if method.label.is_empty()
            || method.label.chars().count() > MAX_TYPING_LABEL_CHARS
            || method.label.chars().any(char::is_control)
            || method.detail.is_empty()
            || method.detail.len() > MAX_INPUT_METHOD_DETAIL_BYTES
            || method.detail.chars().any(char::is_control)
        {
            bail!("the input method's own indicator text is not something a bar could show");
        }
    }
    let Some(notice) = generation.feedback.as_ref() else {
        return Ok(());
    };
    if notice.remaining_micros == 0
        || notice.remaining_micros > feedback_notice_micros(&notice.kind)
    {
        bail!("a desktop feedback overlay outlasts the time one is given");
    }
    match &notice.kind {
        FeedbackKind::Brightness { percent } => {
            if *percent > 100 {
                bail!("a brightness overlay states a brightness above full");
            }
        }
        FeedbackKind::CapsLock { .. } => {}
        FeedbackKind::Microphone(MicrophoneNotice::Working {
            request,
            remaining_micros,
            ..
        }) => {
            if *request == 0 || *remaining_micros == 0 || *remaining_micros > MICROPHONE_WAIT_MICROS
            {
                bail!("a microphone overlay waits on a request this desktop could not have made");
            }
        }
        FeedbackKind::Microphone(MicrophoneNotice::Applied { input, .. }) => {
            if input
                .as_ref()
                .is_some_and(|input| input.is_empty() || input.len() > MAX_INPUT_LABEL_BYTES)
            {
                bail!("a microphone overlay names an input no server could have named");
            }
        }
        FeedbackKind::Microphone(_) | FeedbackKind::PictureText(_) => {}
        FeedbackKind::Dictation(notice) => {
            if notice.follows_session() && generation.dictation.session.is_none() {
                bail!("a dictation overlay says something is under way when nothing is");
            }
        }
        FeedbackKind::QuestionWaiting { application } => {
            if application.is_empty()
                || application.len() > 256
                || application.chars().any(char::is_control)
            {
                bail!("a waiting-question overlay names no app this desktop could have named");
            }
        }
    }
    Ok(())
}

pub(super) const MAX_INPUT_LABEL_BYTES: usize = crate::sound::MAX_DEVICE_LABEL_BYTES;

/// 3s timeout before a pending microphone-mute request turns into an explicit failure notice,
/// avoiding silent failures that leave the user believing they are muted.
pub(super) const MICROPHONE_WAIT_MICROS: u64 = 3 * MICROS_PER_SECOND;

/// True while clock presentation or status presence changes are settling; displaced bar targets
/// must neither highlight nor activate during this window.
pub(super) fn bar_targets_settling() -> bool {
    locale_bar_wait().is_some() || status_bar_wait().is_some()
}

pub(super) fn bar_settle_wait() -> Option<Duration> {
    match (locale_bar_wait(), status_bar_wait()) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (wait, None) | (None, wait) => wait,
    }
}

pub(super) fn bar_blocked_at(state: &DesktopState) -> bool {
    bar_targets_settling()
        && shell_outputs(state)
            .iter()
            .any(|output| output.bar && bar_rect(*output).contains(state.pointer))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StatusTipLayout {
    pub(super) protected: bool,
    pub(super) panel: Rect,
    pub(super) text: String,
}

/// Positions the hovered button's tooltip off the bar's inner edge aligned to the button and
/// clamped within the display; returns None if there is no room.
pub(super) fn status_tip_layout(state: &DesktopState) -> Option<(usize, StatusTipLayout)> {
    let generation = generation_state(state);
    // Suppresses bar tooltips while settling, behind the lock curtain, or under the snipping
    // overlay (the one shell surface that covers a bar).
    if bar_targets_settling() || generation.locked() || generation.snip.is_some() {
        return None;
    }
    let readings = status_readings();
    let (index, over, text, protected) = match (status_button_at(state), status_overflow_at(state))
    {
        (Some((index, button, rectangle)), _) => (
            index,
            rectangle,
            format!(
                "{}: {}",
                status_button_name(button),
                status_button_detail(button, &readings)
            ),
            button == SystemButton::Microphone,
        ),
        (None, Some((index, rectangle))) => (
            index,
            rectangle,
            ui_static("System status").to_owned(),
            false,
        ),
        (None, None) if tray_overflow_button_at(state).is_some() => {
            let (index, rectangle) = tray_overflow_button_at(state)?;
            (
                index,
                rectangle,
                ui_static("More tray icons").to_owned(),
                false,
            )
        }
        (None, None) => match side_bar_caption(state) {
            Some(caption) => caption,
            None => {
                let (index, rectangle, item) = tray_item_boxes_on(state)
                    .into_iter()
                    .find(|(_, rectangle, _)| rectangle.contains(state.pointer))?;
                let text = if item.tooltip.is_empty() {
                    item.title
                } else {
                    item.tooltip
                };
                (index, rectangle, text, false)
            }
        },
    };
    let output = shell_outputs(state).get(index).copied()?;
    tip_beside(output, over, &text, protected).map(|layout| (index, layout))
}

/// Tooltips for side-bar controls that lack inline text room (running recordings, task chips),
/// omitting chips whose window list is open or that are being dragged.
fn side_bar_caption(state: &DesktopState) -> Option<(usize, Rect, String, bool)> {
    let (index, output) = bar_at_pointer(state)?;
    if let Some(slot) = bar_status(output).recording.filter(|slot| {
        slot.contains(state.pointer)
            && (output.edge.is_side() || slot.width <= RECORDING_MARK_LENGTH)
    }) {
        let readout = recording_readout(state)?;
        // Completed recordings already have a persistent note beside the dot.
        return matches!(readout, RecordingReadout::Running { .. })
            .then(|| (index, slot, readout.label(), true));
    }
    if !output.edge.is_side() {
        return None;
    }
    if let Some(chip) = displayed_window_buttons(state, index)
        .into_iter()
        .find(|chip| chip.hitbox().contains(state.pointer))
    {
        let generation = generation_state(state);
        return (open_window_list(state).is_none()
            && generation.bar_drag.is_none()
            && generation.window_menu.is_none())
        .then(|| (index, chip.rectangle, chip.entry.label.to_string(), false));
    }
    None
}

/// Show the outcome beside a column or a row with room only for the dot.
pub(super) fn side_recording_notes(state: &DesktopState) -> Vec<(usize, StatusTipLayout)> {
    let generation = generation_state(state);
    if generation.locked() || generation.snip.is_some() {
        return Vec::new();
    }
    let Some(readout) = recording_readout(state)
        .filter(|readout| !matches!(readout, RecordingReadout::Running { .. }))
    else {
        return Vec::new();
    };
    shell_outputs(state)
        .into_iter()
        .enumerate()
        .filter(|(_, output)| output.shows_bar())
        .filter_map(|(index, output)| {
            let over = bar_status(output).recording?;
            if !output.edge.is_side() && over.width > RECORDING_MARK_LENGTH {
                return None;
            }
            Some((index, tip_beside(output, over, &readout.label(), true)?))
        })
        .collect()
}

/// One line of words standing on the bar's inner edge beside the control it
/// is about, pulled back inside the display. Nothing where there is no room
/// for it.
fn tip_beside(
    output: ShellOutput,
    over: Rect,
    text: &str,
    protected: bool,
) -> Option<StatusTipLayout> {
    let area = work_area(output);
    let bar = bar_rect(output);
    let clear = clear_of_bar(output);
    let _trusted = protected.then(seeddesk_ui::appearance::TrustedSurface::enter);
    let s = shell_spacing();
    let padding = shell_px(s.status_tip_padding);
    let gap = shell_px(s.status_tip_gap);
    let text = fitted_text(
        detail_font(),
        text,
        shell_px(s.status_tip_max_width) - padding * 2,
    );
    let width = text_width(detail_font(), &text) + padding * 2;
    let height = detail_font().line_height + padding;
    let x = (over.x + over.width / 2 - width / 2).clamp(area.x, (area.right() - width).max(area.x));
    let y =
        (over.y + over.height / 2 - height / 2).clamp(area.y, (area.bottom() - height).max(area.y));
    let (x, y) = match output.edge {
        BarEdge::Bottom => (x, bar.y - gap - height),
        BarEdge::Top => (x, bar.bottom() + gap),
        BarEdge::Left => (bar.right() + gap, y),
        BarEdge::Right => (bar.x - gap - width, y),
    };
    let panel = Rect {
        x,
        y,
        width,
        height,
    };
    rectangle_fits(panel, clear).then_some(StatusTipLayout {
        panel,
        text,
        protected,
    })
}

pub(super) fn feedback_notice_label(kind: &FeedbackKind) -> String {
    match kind {
        FeedbackKind::Brightness { percent } => format!("{percent}%"),
        FeedbackKind::CapsLock { on: true } => ui_static("Caps Lock on").to_owned(),
        FeedbackKind::CapsLock { on: false } => ui_static("Caps Lock off").to_owned(),
        FeedbackKind::Microphone(notice) => microphone_notice_label(notice),
        FeedbackKind::PictureText(notice) => picture_text_notice_label(*notice),
        FeedbackKind::Dictation(notice) => dictation_notice_label(*notice).to_owned(),
        FeedbackKind::QuestionWaiting { application } => question_waiting_label(application),
    }
}

/// Phrases OCR feedback strictly around the copied picture having no readable writing,
/// intentionally omitting technical terms (models, recognition, converters, media types).
pub(super) fn picture_text_notice_label(notice: PictureTextNotice) -> String {
    match notice {
        PictureTextNotice::Empty => ui_static("No writing found in the copied picture").to_owned(),
        PictureTextNotice::Failed => ui_static("The copied picture could not be read").to_owned(),
        PictureTextNotice::TimedOut => {
            ui_static("Reading the copied picture took too long").to_owned()
        }
    }
}

/// Includes the default input's device name whenever available so users with multiple microphones
/// know which device the key toggled.
pub(super) fn microphone_notice_label(notice: &MicrophoneNotice) -> String {
    match notice {
        MicrophoneNotice::Working { muting: true, .. } => {
            ui_static("Muting the microphone").to_owned()
        }
        MicrophoneNotice::Working { muting: false, .. } => {
            ui_static("Unmuting the microphone").to_owned()
        }
        MicrophoneNotice::Applied { input, muted } => {
            let state = if *muted {
                ui_static("muted")
            } else {
                ui_static("unmuted")
            };
            match input {
                Some(input) => format!("{input} {state}"),
                None => format!("{} {state}", ui_static("Microphone")),
            }
        }
        MicrophoneNotice::Unavailable => ui_static("No microphone to mute").to_owned(),
        MicrophoneNotice::Failed => ui_static("The microphone was not changed").to_owned(),
        MicrophoneNotice::Changed => {
            ui_static("The default microphone changed. Nothing was muted").to_owned()
        }
    }
}

/// Shows feedback on the pointer's screen (matching the volume panel) and clears the volume notice,
/// since both share one overlay slot and would overlap.
pub(super) fn show_feedback(state: &mut DesktopState, kind: FeedbackKind) {
    if state.outputs.is_empty() {
        return;
    }
    let output = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0);
    // Log only kind/class for harness verification; never log user device names.
    eprintln!("desktop_key_feedback kind={}", feedback_kind_name(&kind));
    update_generation_state(state, |generation| {
        generation.volume = None;
        generation.feedback = Some(FeedbackNotice {
            output,
            remaining_micros: feedback_notice_micros(&kind),
            kind: kind.clone(),
        });
    });
}

/// Uses a longer timeout for QuestionWaiting than key-press notices because the user did not just
/// press a key and needs time to notice and read it.
pub(super) fn feedback_notice_micros(kind: &FeedbackKind) -> u64 {
    match kind {
        FeedbackKind::QuestionWaiting { .. } => QUESTION_WAITING_NOTICE_MICROS,
        _ => VOLUME_NOTICE_MICROS,
    }
}

/// What one overlay is about, in the bounded vocabulary a log may carry.
pub(super) fn feedback_kind_name(kind: &FeedbackKind) -> &'static str {
    match kind {
        FeedbackKind::Brightness { .. } => "brightness",
        FeedbackKind::CapsLock { on: true } => "caps_lock_on",
        FeedbackKind::CapsLock { on: false } => "caps_lock_off",
        FeedbackKind::Microphone(MicrophoneNotice::Working { .. }) => "microphone_asking",
        FeedbackKind::Microphone(MicrophoneNotice::Applied { muted: true, .. }) => {
            "microphone_muted"
        }
        FeedbackKind::Microphone(MicrophoneNotice::Applied { muted: false, .. }) => {
            "microphone_unmuted"
        }
        FeedbackKind::Microphone(MicrophoneNotice::Unavailable) => "microphone_unavailable",
        FeedbackKind::Microphone(MicrophoneNotice::Failed) => "microphone_failed",
        FeedbackKind::Microphone(MicrophoneNotice::Changed) => "microphone_changed",
        FeedbackKind::PictureText(PictureTextNotice::Empty) => "picture_text_empty",
        FeedbackKind::PictureText(PictureTextNotice::Failed) => "picture_text_failed",
        FeedbackKind::PictureText(PictureTextNotice::TimedOut) => "picture_text_timed_out",
        FeedbackKind::Dictation(notice) => dictation_notice_name(*notice),
        FeedbackKind::QuestionWaiting { .. } => "question_waiting",
    }
}

pub(super) fn advance_feedback_notice(state: &mut DesktopState, elapsed_micros: u64) {
    let Some(notice) = generation_state(state).feedback.clone() else {
        return;
    };
    // An open microphone, and the words it heard being written, are shown
    // for exactly as long as they are true, not for a notice's time.
    if matches!(&notice.kind, FeedbackKind::Dictation(dictation) if dictation.follows_session()) {
        return;
    }
    let waiting = matches!(
        notice.kind,
        FeedbackKind::Microphone(MicrophoneNotice::Working { .. })
    );
    // A microphone request the server has not answered is the one thing here
    // that is still happening rather than still being read, so it is followed
    // rather than merely counted down.
    let kind = advance_microphone_notice(notice.kind.clone(), elapsed_micros);
    // While pending, the overlay stays up until the sound server answers, then resets
    // remaining_micros so the final muted/failed outcome gets a full display window.
    let settled = waiting
        && !matches!(
            kind,
            FeedbackKind::Microphone(MicrophoneNotice::Working { .. })
        );
    let left = if waiting && !settled {
        notice.remaining_micros
    } else if settled {
        VOLUME_NOTICE_MICROS
    } else {
        notice.remaining_micros.saturating_sub(elapsed_micros)
    };
    update_generation_state(state, |generation| {
        generation.feedback = (left > 0).then(|| FeedbackNotice {
            remaining_micros: left,
            kind: kind.clone(),
            ..notice
        });
    });
}

fn advance_microphone_notice(kind: FeedbackKind, elapsed_micros: u64) -> FeedbackKind {
    let FeedbackKind::Microphone(MicrophoneNotice::Working {
        request,
        remaining_micros,
        muting,
    }) = kind
    else {
        return kind;
    };
    let settled = match crate::sound::microphone_outcome(request) {
        crate::sound::MicrophoneOutcome::Pending => None,
        crate::sound::MicrophoneOutcome::Applied { label, muted } => {
            Some(MicrophoneNotice::Applied {
                input: label.and_then(|label| crate::sound::bounded_label(label.as_bytes())),
                muted,
            })
        }
        crate::sound::MicrophoneOutcome::Unavailable => Some(MicrophoneNotice::Unavailable),
        crate::sound::MicrophoneOutcome::Failed => Some(MicrophoneNotice::Failed),
        crate::sound::MicrophoneOutcome::Changed => Some(MicrophoneNotice::Changed),
    };
    if let Some(settled) = settled {
        let settled = FeedbackKind::Microphone(settled);
        eprintln!("desktop_key_feedback kind={}", feedback_kind_name(&settled));
        return settled;
    }
    let left = remaining_micros.saturating_sub(elapsed_micros);
    if left == 0 {
        // A server that never answered has not muted anything as far as this
        // desktop can prove, and saying so is the only honest answer left.
        return FeedbackKind::Microphone(MicrophoneNotice::Failed);
    }
    FeedbackKind::Microphone(MicrophoneNotice::Working {
        request,
        remaining_micros: left,
        muting,
    })
}

/// Asks to be woken while the feedback overlay still has time to stand, and
/// much sooner while it is waiting on the sound server, so the answer reaches
/// the screen when it arrives rather than at the next thing that happens.
pub(super) fn settle_feedback_notice(state: &mut DesktopState) {
    let Some(notice) = generation_state(state).feedback.clone() else {
        return;
    };
    // A dictation's own answer ends its overlay; no clock needs to.
    if matches!(&notice.kind, FeedbackKind::Dictation(dictation) if dictation.follows_session()) {
        return;
    }
    let waiting = matches!(
        notice.kind,
        FeedbackKind::Microphone(MicrophoneNotice::Working { .. })
    );
    let wake = if waiting {
        MICROPHONE_POLL_MICROS
    } else {
        notice.remaining_micros
    };
    request_wake(state, wake.max(MIN_DESKTOP_WAKE_MICROS));
}

/// How often the desktop looks for the sound server's answer to a microphone
/// key. Often enough that the overlay changes while somebody is still looking
/// at it, and far short of a wake-up per frame.
pub(super) const MICROPHONE_POLL_MICROS: u64 = 60_000;

/// Handles both the mic key and microphone-mute action (always shown even without a sound server,
/// unlike the navigation-only bar button). While locked, it only ever mutes and never unmutes.
pub(super) fn handle_microphone_mute_key(state: &mut DesktopState) -> DesktopAction {
    let input = crate::sound::default_input();
    let Some(muted) = input.muted else {
        show_feedback(
            state,
            FeedbackKind::Microphone(MicrophoneNotice::Unavailable),
        );
        return DesktopAction::None;
    };
    // An already muted input asked to mute again stays muted; the server
    // acknowledges it and the fresh description settles the notice.
    let mute = generation_state(state).locked() || !muted;
    let request = crate::sound::ask_for_microphone_mute(mute);
    show_feedback(
        state,
        FeedbackKind::Microphone(MicrophoneNotice::Working {
            request,
            remaining_micros: MICROPHONE_WAIT_MICROS,
            muting: mute,
        }),
    );
    DesktopAction::None
}

/// Reads the seat's actual Caps Lock state rather than key-down events, because a second keyboard,
/// VT switch, or keymap change can flip Caps Lock externally.
pub(super) fn settle_caps_lock(state: &mut DesktopState) {
    let now = state.keyboard.caps_lock;
    let epoch = state.keyboard.epoch;
    let before = generation_state(state).caps_lock;
    // Skip write when unchanged: runs on every request (including pointer motion) and
    // update_generation_state serializes whole state.
    if before == Some((now, epoch)) {
        return;
    }
    update_generation_state(state, |generation| {
        generation.caps_lock = Some((now, epoch));
    });
    match before {
        // The first reading of a session, and the first after a new keymap,
        // say nothing: nobody pressed anything, and the seat is simply being
        // met for the first time.
        None => {}
        Some((_, seen)) if seen != epoch => {}
        Some((seen, _)) if seen != now => {
            show_feedback(state, FeedbackKind::CapsLock { on: now });
        }
        Some(_) => {}
    }
}
