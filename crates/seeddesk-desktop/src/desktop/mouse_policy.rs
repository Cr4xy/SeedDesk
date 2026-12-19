//! Session-owned pointing-device preferences and the authenticated service
//! Settings' mouse page asks.
use super::*;

// Bump requires writers to retain enabled state and wheel amount; older Settings must reopen.
const MOUSE_SERVICE_VERSION: u32 = 3;

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum MouseRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
        settings: PointerSettings,
        #[serde(default)]
        authority: Option<ChoiceAuthority>,
    },
    Reset {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
        #[serde(default)]
        authority: Option<ChoiceAuthority>,
    },
    /// Forget which device identities were ever seen shared, so a device
    /// refused because of an earlier collision can be matched again.
    ForgetHistory {
        service: String,
        version: u32,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum MouseControl {
    Enabled,
    WheelScrollFactor,
    Speed,
    Acceleration,
    LeftHanded,
    NaturalScroll,
    Tap,
    DisableWhileTyping,
}

impl MouseControl {
    const ALL: [Self; 8] = [
        Self::Enabled,
        Self::WheelScrollFactor,
        Self::Speed,
        Self::Acceleration,
        Self::LeftHanded,
        Self::NaturalScroll,
        Self::Tap,
        Self::DisableWhileTyping,
    ];
}

/// Snapshot of what a window knew when the choice was made, so retrying against a fresh device list
/// cannot overwrite a newer choice made by another window for the same control.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ChoiceAuthority {
    /// The asking window's own identity, so its own earlier choices never
    /// count against it.
    origin: u64,
    /// The `choices` the window had been told when the person chose.
    since: u64,
    epoch: u64,
    /// The controls this choice sets. A reset sets every one of them.
    #[serde(default)]
    chosen: Vec<MouseControl>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
struct ControlChoice {
    revision: u64,
    origin: u64,
    /// The latest choice by any window other than `origin`.
    other: u64,
}

/// Tracks which window last chose each device control across reloads via generation state; a fresh
/// desktop starts a new epoch so stale counts from an older desktop cannot pass as current.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct MouseChoiceAuthority {
    epoch: u64,
    revision: u64,
    controls: BTreeMap<String, BTreeMap<MouseControl, ControlChoice>>,
}

impl MouseChoiceAuthority {
    fn begin(&mut self) {
        while self.epoch == 0 {
            use std::hash::BuildHasher;
            self.epoch = std::collections::hash_map::RandomState::new().hash_one(self.revision);
        }
    }

    fn superseded(&self, key: &str, ask: &ChoiceAuthority, chosen: &[MouseControl]) -> bool {
        if ask.epoch != self.epoch {
            return true;
        }
        self.controls.get(key).is_some_and(|controls| {
            chosen.iter().any(|control| {
                controls.get(control).is_some_and(|choice| {
                    let foreign = if choice.origin == ask.origin {
                        choice.other
                    } else {
                        choice.revision
                    };
                    foreign > ask.since
                })
            })
        })
    }

    /// Count one admitted explicit choice, even one equal to what stands.
    fn admit(&mut self, key: &str, origin: u64, chosen: &[MouseControl], present: &[String]) {
        self.controls
            .retain(|kept, _| kept == key || present.iter().any(|key| key == kept));
        self.revision += 1;
        let controls = self.controls.entry(key.to_owned()).or_default();
        for control in chosen {
            let choice = controls.entry(*control).or_default();
            if choice.origin != origin {
                choice.other = choice.revision;
            }
            choice.revision = self.revision;
            choice.origin = origin;
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct MouseDeviceView {
    device: u64,
    name: String,
    motion_observed: bool,
    kind: PointerDeviceKind,
    association: String,
    current: PointerSettings,
    defaults: PointerSettings,
    configured: PointerSettings,
    problem: Option<String>,
    /// Whether forgetting the remembered identity history would let this
    /// device, which cannot be changed now, be changed again.
    forgettable: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum MouseReply {
    Devices {
        version: u32,
        serial: u64,
        devices: Vec<MouseDeviceView>,
        truncated: bool,
        unsaved: bool,
        notice: Option<String>,
        /// How many explicit choices this desktop has counted; a window
        /// sends it back as `since` with the choice the person makes.
        choices: u64,
        epoch: u64,
        /// Whether any shared device identity is remembered, which is what
        /// forgetting the history would clear.
        history: bool,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
    Superseded {
        version: u32,
    },
}

#[derive(Clone)]
enum PendingPointer {
    Restore,
    Query(u64),
    Change {
        request: u64,
        key: String,
        settings: PointerSettings,
    },
    Reconcile,
}

#[derive(Default)]
struct MousePolicyRuntime {
    started: bool,
    sequence: u32,
    inventory: PointerDeviceInventory,
    pending: BTreeMap<u64, PendingPointer>,
    /// The mouse page's questions that arrived while a change was being
    /// carried out, answered once it has settled. See [`answer_held`].
    held: Vec<u64>,
    reconcile: bool,
    saving: Option<(u64, BTreeMap<String, PointerSettings>)>,
    notice: Option<String>,
}

thread_local! {
    static MOUSE: RefCell<MousePolicyRuntime> = RefCell::new(MousePolicyRuntime::default());
}

impl MousePolicyRuntime {
    fn request(&mut self, pending: PendingPointer) -> u64 {
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("pointer request sequence exhausted");
        let id = (u64::from(std::process::id()) << 32) | u64::from(self.sequence);
        self.pending.insert(id, pending);
        id
    }
    fn changing(&self) -> bool {
        self.saving.is_some()
            || self
                .pending
                .values()
                .any(|pending| !matches!(pending, PendingPointer::Query(_)))
    }
}

/// No event-node identity or display name participates in matching. A device
/// without a serial can only be associated with its physical connection, and
/// the app says so. A missing or duplicated identity is never guessed.
fn pointer_key(device: &PointerDevice) -> Option<String> {
    let identity = &device.identity;
    let (scope, value) = if !identity.serial.is_empty() {
        ("serial", &identity.serial)
    } else if !identity.port.is_empty() {
        ("port", &identity.port)
    } else {
        return None;
    };
    Some(
        serde_json::to_string(&(
            &device.kind,
            identity.vendor,
            identity.product,
            &identity.bus,
            &identity.interface,
            scope,
            value,
        ))
        .expect("bounded device identity"),
    )
}

/// A serial known to be shared cannot follow a device between connections.
/// Separate physical connections can still carry explicitly labelled choices.
fn preference_key(preferences: &PersistentState, device: &PointerDevice) -> Option<String> {
    let key = pointer_key(device)?;
    if !preferences.mouse_identity_conflicts.contains(&key) {
        return Some(key);
    }
    let connected = connection_key(device, key)?;
    (!preferences.mouse_identity_conflicts.contains(&connected)).then_some(connected)
}

/// The key a device whose serial is known to be shared falls back to: that
/// serial on this one physical connection.
fn connection_key(device: &PointerDevice, key: String) -> Option<String> {
    if device.identity.serial.is_empty() || device.identity.port.is_empty() {
        return None;
    }
    let connected = serde_json::to_string(&("connection", key, &device.identity.port)).ok()?;
    (connected.len() <= 1024).then_some(connected)
}

fn matching_problem(
    preferences: &PersistentState,
    inventory: &PointerDeviceInventory,
    device: &PointerDevice,
) -> Option<String> {
    if let Some(problem) = &device.problem {
        return Some(problem.clone());
    }
    // Only an earlier desktop sets this; forgetting the history clears it.
    if preferences.mouse_identity_history_exhausted {
        return Some(
            "Too many devices reporting the same identity were remembered to match preferences safely. Choose Forget device history to match them again."
                .to_owned(),
        );
    }
    if inventory.truncated {
        return Some("Too many pointing devices are connected to identify them safely. Disconnect some and refresh.".to_owned());
    }
    let Some(key) = preference_key(preferences, device) else {
        return Some(if pointer_key(device).is_none() {
            "This device supplies no stable serial or connection identity, so separate preferences cannot be saved safely."
        } else {
            "Devices have reported this same identity and connection. Their separate preferences cannot be matched safely, even when only one is connected."
        }.to_owned());
    };
    if inventory
        .devices
        .iter()
        .filter(|other| preference_key(preferences, other).as_ref() == Some(&key))
        .count()
        != 1
    {
        return Some("These devices report the same identity. Disconnect the duplicate and refresh; their preferences have not been shared.".to_owned());
    }
    None
}

fn mouse_reply(request: u64, reply: MouseReply) -> DesktopAction {
    json_service_reply(request, reply)
}
fn mouse_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    mouse_reply(
        request,
        MouseReply::Unavailable {
            version: MOUSE_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}
fn mouse_devices_reply(
    state: &DesktopState,
    request: u64,
    inventory: &PointerDeviceInventory,
    notice: Option<String>,
) -> DesktopAction {
    let preferences = persistent_state(state);
    let forgotten = remembered_conflicts(&without_identity_history(&preferences), inventory);
    mouse_reply(
        request,
        MouseReply::Devices {
            version: MOUSE_SERVICE_VERSION,
            serial: inventory.serial,
            truncated: inventory.truncated,
            unsaved: generation_state(state).mouse_preferences_unsaved,
            notice,
            choices: generation_state(state).mouse_choice_authority.revision,
            epoch: generation_state(state).mouse_choice_authority.epoch,
            history: has_identity_history(&preferences),
            devices: inventory
                .devices
                .iter()
                .map(|device| MouseDeviceView {
                    device: device.device,
                    name: device.name.clone(),
                    motion_observed: device.motion_observed,
                    kind: device.kind.clone(),
                    association: if preference_key(&preferences, device).is_none() {
                        "Preferences cannot be matched safely".to_owned()
                    } else if !device.identity.serial.is_empty()
                        && preference_key(&preferences, device) == pointer_key(device)
                    {
                        format!(
                            "Device serial: {}. Preferences follow this device.",
                            device.identity.serial
                        )
                    } else if !device.identity.port.is_empty() {
                        format!("Preferences use this connection: {}", device.identity.port)
                    } else {
                        "Device identity unavailable".to_owned()
                    },
                    current: device.current.clone(),
                    defaults: device.defaults.clone(),
                    configured: device.configured.clone(),
                    problem: matching_problem(&preferences, inventory, device),
                    forgettable: matching_problem(&preferences, inventory, device).is_some()
                        && matching_problem(&forgotten, inventory, device).is_none(),
                })
                .collect(),
        },
    )
}

pub(super) fn validate_mouse_preferences(
    preferences: &BTreeMap<String, PointerSettings>,
) -> Result<()> {
    if preferences.len() > MAX_POINTER_DEVICES {
        bail!("too many saved pointing devices");
    }
    for (key, settings) in preferences {
        if key.len() > 1024 || key.is_empty() {
            bail!("invalid saved pointing device identity");
        }
        settings.validate()?;
    }
    Ok(())
}

fn remember_identity_conflicts(state: &mut DesktopState, inventory: &PointerDeviceInventory) {
    let before = owned_persistent_state(state);
    let candidate = remembered_conflicts(&before, inventory);
    if candidate != before {
        update_persistent_state(state, |preferences| *preferences = candidate);
        update_generation_state(state, |generation| {
            generation.mouse_preferences_unsaved = true
        });
    }
}

/// Records shared identities in bounded oldest-first history, evicting only disconnected entries;
/// when full or inventory is truncated, new collisions go unremembered since currently connected
/// duplicates are refused anyway without harming other devices.
fn remembered_conflicts(
    before: &PersistentState,
    inventory: &PointerDeviceInventory,
) -> PersistentState {
    let mut candidate = before.clone();
    let connected = (!inventory.truncated).then(|| connected_identities(inventory));
    // First remember shared serials, then detect a shared physical connection
    // even among devices which have already fallen back from those serials.
    for use_connections in [false, true] {
        let mut counts = BTreeMap::new();
        for device in &inventory.devices {
            let key = if use_connections {
                preference_key(&candidate, device)
            } else {
                pointer_key(device)
            };
            if let Some(key) = key {
                *counts.entry(key).or_insert(0usize) += 1;
            }
        }
        for (key, count) in counts {
            if count < 2 || key.len() > 1024 || candidate.mouse_identity_conflicts.contains(&key) {
                continue;
            }
            if candidate.mouse_identity_conflicts.len() >= MAX_POINTER_DEVICES
                && !forget_oldest_disconnected(&mut candidate, connected.as_ref())
            {
                continue;
            }
            candidate.mouse_identity_conflicts.push(key);
        }
    }
    while serde_json::to_vec(&candidate).map_or(true, |bytes| {
        bytes.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
    }) {
        if !forget_oldest_disconnected(&mut candidate, connected.as_ref()) {
            return before.clone();
        }
    }
    candidate
}

/// Every history entry a connected device could have recorded: its identity
/// and, should that identity be shared, its connection.
fn connected_identities(inventory: &PointerDeviceInventory) -> BTreeSet<String> {
    inventory
        .devices
        .iter()
        .filter_map(|device| {
            let key = pointer_key(device)?;
            Some([connection_key(device, key.clone()), Some(key)])
        })
        .flatten()
        .flatten()
        .collect()
}

fn forget_oldest_disconnected(
    preferences: &mut PersistentState,
    connected: Option<&BTreeSet<String>>,
) -> bool {
    let Some(connected) = connected else {
        return false;
    };
    let Some(oldest) = preferences
        .mouse_identity_conflicts
        .iter()
        .position(|key| !connected.contains(key))
    else {
        return false;
    };
    preferences.mouse_identity_conflicts.remove(oldest);
    true
}

fn has_identity_history(preferences: &PersistentState) -> bool {
    !preferences.mouse_identity_conflicts.is_empty() || preferences.mouse_identity_history_exhausted
}

fn without_identity_history(preferences: &PersistentState) -> PersistentState {
    PersistentState {
        mouse_identity_conflicts: Vec::new(),
        mouse_identity_history_exhausted: false,
        ..preferences.clone()
    }
}

/// Forget every remembered shared identity, and the mark an earlier desktop
/// left when its history filled, then remember again only what the devices
/// connected now show shared. The answer waits for the save, as a change does.
fn forget_identity_history(
    state: &mut DesktopState,
    runtime: &mut MousePolicyRuntime,
    request: u64,
) -> DesktopAction {
    let before = owned_persistent_state(state);
    let forgotten = remembered_conflicts(&without_identity_history(&before), &runtime.inventory);
    if forgotten == before {
        return mouse_devices_reply(
            state,
            request,
            &runtime.inventory,
            mouse_notice(state, runtime),
        );
    }
    update_persistent_state(state, |preferences| *preferences = forgotten);
    update_generation_state(state, |generation| {
        generation.mouse_preferences_unsaved = true
    });
    runtime.saving = Some((request, persistent_state(state).mouse_devices.clone()));
    // Devices the history refused take their saved choices again once the
    // save has settled.
    runtime.reconcile = true;
    DesktopAction::None
}

pub(super) fn validate_mouse_identity_history(preferences: &PersistentState) -> Result<()> {
    let conflicts = &preferences.mouse_identity_conflicts;
    if conflicts.len() > MAX_POINTER_DEVICES
        || conflicts
            .iter()
            .any(|key| key.is_empty() || key.len() > 1024)
        || conflicts.iter().collect::<BTreeSet<_>>().len() != conflicts.len()
    {
        bail!("invalid pointing device identity history");
    }
    Ok(())
}

fn reconcile_mouse(state: &DesktopState, runtime: &mut MousePolicyRuntime) -> DesktopAction {
    if runtime.changing() {
        runtime.reconcile = true;
        return DesktopAction::None;
    }
    runtime.reconcile = false;
    let preferences = persistent_state(state);
    let configurations = runtime
        .inventory
        .devices
        .iter()
        .filter_map(|device| {
            // Ambiguity actively withdraws previous overrides as well as refusing
            // new ones. A later duplicate must not inherit the first one's choice.
            let settings = if matching_problem(&preferences, &runtime.inventory, device).is_none() {
                preference_key(&preferences, device)
                    .and_then(|key| preferences.mouse_devices.get(&key))
                    .cloned()
                    .unwrap_or_default()
            } else {
                PointerSettings::default()
            };
            (settings != device.configured && device.problem.is_none()).then_some(
                PointerDeviceConfiguration {
                    device: device.device,
                    settings,
                },
            )
        })
        .collect::<Vec<_>>();
    if configurations.is_empty() {
        return DesktopAction::None;
    }
    let request = runtime.request(PendingPointer::Reconcile);
    DesktopAction::ConfigurePointerDevices {
        request,
        serial: runtime.inventory.serial,
        configurations,
    }
}

fn mouse_notice(state: &DesktopState, runtime: &MousePolicyRuntime) -> Option<String> {
    if generation_state(state).mouse_preferences_unsaved {
        Some(
            "Current settings are not confirmed saved. Try the change again to save them."
                .to_owned(),
        )
    } else {
        runtime.notice.clone()
    }
}

/// Holds list queries until in-flight apply/save finishes; answering mid-change would report an
/// unconfirmed save and trigger a retry that the desktop refuses while busy.
fn answer_held(state: &DesktopState, runtime: &mut MousePolicyRuntime) -> DesktopAction {
    if runtime.changing() {
        return DesktopAction::None;
    }
    let notice = mouse_notice(state, runtime);
    let held = std::mem::take(&mut runtime.held);
    desktop_actions(
        held.into_iter()
            .map(|request| mouse_devices_reply(state, request, &runtime.inventory, notice.clone())),
    )
}

pub(super) fn reconcile_mouse_preferences(state: &DesktopState) -> DesktopAction {
    let started = MOUSE.with(|runtime| runtime.borrow().started);
    if !started {
        return settle_mouse();
    }
    MOUSE.with(|runtime| reconcile_mouse(state, &mut runtime.borrow_mut()))
}

/// Starts once independently of the app. Read-only app queries never run this
/// reconciliation; arrivals and the generation's clock own restoration.
pub(super) fn settle_mouse() -> DesktopAction {
    MOUSE.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if runtime.started {
            return DesktopAction::None;
        }
        runtime.started = true;
        let request = runtime.request(PendingPointer::Restore);
        DesktopAction::QueryPointerDevices { request }
    })
}

pub(super) fn receive_pointer_devices(
    state: &mut DesktopState,
    request: Option<u64>,
    inventory: PointerDeviceInventory,
    error: Option<String>,
) -> DesktopAction {
    MOUSE.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let pending = request.and_then(|request| runtime.pending.remove(&request));
        if request.is_some() && pending.is_none() {
            return DesktopAction::None;
        }
        if inventory.serial >= runtime.inventory.serial {
            if request.is_none()
                && error.is_none()
                && runtime.started
                && !inventory.truncated
                && !runtime.inventory.truncated
            {
                if inventory.devices.iter().any(|new| {
                    !runtime
                        .inventory
                        .devices
                        .iter()
                        .any(|old| old.device == new.device)
                }) {
                    crate::cue::play_event(crate::cue::Event::DeviceConnected);
                    react_to(Happening::DeviceConnected, None);
                }
                if runtime
                    .inventory
                    .devices
                    .iter()
                    .any(|old| !inventory.devices.iter().any(|new| old.device == new.device))
                {
                    crate::cue::play_event(crate::cue::Event::DeviceRemoved);
                    react_to(Happening::DeviceRemoved, None);
                }
            }
            runtime.inventory = inventory;
        }
        if request.is_none() && error.is_none() {
            runtime.started = true;
        }
        if error.is_none()
            && (request.is_none() || matches!(pending, Some(PendingPointer::Restore)))
        {
            remember_identity_conflicts(state, &runtime.inventory);
        }
        let action = match pending {
            Some(PendingPointer::Query(request)) => {
                return match error {
                    Some(error) => mouse_unavailable(request, error),
                    // A change began after this question was put to the
                    // broker, so the list it brought back may be half of it.
                    None if runtime.changing() => {
                        runtime.held.push(request);
                        DesktopAction::None
                    }
                    None => mouse_devices_reply(
                        state,
                        request,
                        &runtime.inventory,
                        mouse_notice(state, &runtime),
                    ),
                };
            }
            Some(PendingPointer::Change {
                request,
                key,
                settings,
            }) => match error {
                Some(error) => mouse_unavailable(request, error),
                None => {
                    let unchanged = persistent_state(state)
                        .mouse_devices
                        .get(&key)
                        .cloned()
                        .unwrap_or_default()
                        == settings;
                    update_persistent_state(state, |persistent| {
                        if settings == PointerSettings::default() {
                            persistent.mouse_devices.remove(&key);
                        } else {
                            persistent
                                .mouse_devices
                                .insert(key.clone(), settings.clone());
                        }
                    });
                    if unchanged && !generation_state(state).mouse_preferences_unsaved {
                        mouse_devices_reply(
                            state,
                            request,
                            &runtime.inventory,
                            mouse_notice(state, &runtime),
                        )
                    } else {
                        update_generation_state(state, |generation| {
                            generation.mouse_preferences_unsaved = true
                        });
                        runtime.saving =
                            Some((request, persistent_state(state).mouse_devices.clone()));
                        if unchanged {
                            DesktopAction::SavePersistentState { request: None }
                        } else {
                            DesktopAction::None
                        }
                    }
                }
            },
            Some(PendingPointer::Reconcile) => {
                // Retain refused preferences on hardware error without retrying.
                runtime.notice =
                    error.map(|error| format!("Saved preferences could not be restored. {error}"));
                DesktopAction::None
            }
            Some(PendingPointer::Restore) | None => {
                if error.is_none() {
                    runtime.reconcile = true;
                }
                DesktopAction::None
            }
        };
        let action = if runtime.reconcile {
            desktop_actions([action, reconcile_mouse(state, &mut runtime)])
        } else {
            action
        };
        desktop_actions([action, answer_held(state, &mut runtime)])
    })
}

pub(super) fn handle_mouse_service_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<MouseRequest>(&body) else {
        return mouse_unavailable(
            request,
            "Settings sent an unsupported request. Close and reopen Settings.",
        );
    };
    let (service, version) = match &call {
        MouseRequest::Query { service, version }
        | MouseRequest::ForgetHistory { service, version }
        | MouseRequest::Set {
            service, version, ..
        }
        | MouseRequest::Reset {
            service, version, ..
        } => (service, *version),
    };
    if descriptor || service != "pointer_devices" || version != MOUSE_SERVICE_VERSION {
        return mouse_unavailable(
            request,
            "Settings and this desktop are incompatible. Restart SeedDesk and reopen Settings.",
        );
    }
    if generation_state(state).mouse_choice_authority.epoch == 0 {
        update_generation_state(state, |generation| {
            generation.mouse_choice_authority.begin()
        });
    }
    MOUSE.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if runtime.pending.len() + runtime.held.len() >= 8 {
            return mouse_unavailable(
                request,
                "Another device request is in progress. Wait a moment and refresh.",
            );
        }
        let (serial, device, settings, authority) = match call {
            MouseRequest::Query { .. } => {
                if runtime.changing() {
                    runtime.held.push(request);
                    return DesktopAction::None;
                }
                let request = runtime.request(PendingPointer::Query(request));
                return DesktopAction::QueryPointerDevices { request };
            }
            MouseRequest::ForgetHistory { .. } => {
                if matches!(state.display_change, DisplayChange::Pending { .. } | DisplayChange::Saving { .. }) {
                    return mouse_unavailable(
                        request,
                        "Finish confirming or reverting the display changes, then try again.",
                    );
                }
                if runtime.changing() {
                    return mouse_unavailable(
                        request,
                        "Device settings are changing. Refresh the list and try again.",
                    );
                }
                return forget_identity_history(state, &mut runtime, request);
            }
            MouseRequest::Set {
                serial,
                device,
                settings,
                authority,
                ..
            } => (serial, device, settings, authority),
            MouseRequest::Reset {
                serial,
                device,
                authority,
                ..
            } => (
                serial,
                device,
                PointerSettings::default(),
                authority.map(|authority| ChoiceAuthority {
                    chosen: MouseControl::ALL.to_vec(),
                    ..authority
                }),
            ),
        };
        if matches!(state.display_change, DisplayChange::Pending { .. } | DisplayChange::Saving { .. }) {
            return mouse_unavailable(
                request,
                "Finish confirming or reverting the display changes, then try again.",
            );
        }
        if runtime.changing() || serial != runtime.inventory.serial {
            return mouse_unavailable(
                request,
                "Device settings are changing. Refresh the list and try again.",
            );
        }
        let Some(target) = runtime
            .inventory
            .devices
            .iter()
            .find(|entry| entry.device == device)
        else {
            return mouse_unavailable(
                request,
                "The selected device disconnected. Refresh the device list.",
            );
        };
        if let Some(problem) = matching_problem(&persistent_state(state), &runtime.inventory, target) {
            return mouse_unavailable(request, problem);
        }
        if let Err(error) = settings.resolve(&target.defaults) {
            return mouse_unavailable(request, error.to_string());
        }
        let key = preference_key(&persistent_state(state), target).expect("validated identity");
        // Checked before anything else can refuse: an older choice is
        // retired, not asked about again against a newer device list.
        if let Some(authority) = &authority {
            if generation_state(state).mouse_choice_authority.superseded(
                &key,
                authority,
                &authority.chosen,
            ) {
                return mouse_reply(
                    request,
                    MouseReply::Superseded {
                        version: MOUSE_SERVICE_VERSION,
                    },
                );
            }
        }
        let mut preferences = persistent_state(state).mouse_devices.clone();
        if settings != PointerSettings::default() {
            preferences.insert(key.clone(), settings.clone());
        } else {
            preferences.remove(&key);
        }
        if let Err(error) = validate_mouse_preferences(&preferences) {
            return mouse_unavailable(request, format!("Preferences could not be saved: {error}"));
        }
        let mut complete = owned_persistent_state(state);
        complete.mouse_devices = preferences;
        if serde_json::to_vec(&complete).map_or(true, |bytes| bytes.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES - 1024) {
            return mouse_unavailable(request, "There is no room to save another device preference. Reset an unused device's preferences first.");
        }
        let present = {
            let preferences = persistent_state(state);
            runtime
                .inventory
                .devices
                .iter()
                .filter_map(|device| preference_key(&preferences, device))
                .collect::<Vec<_>>()
        };
        // A window that names no authority is an older Settings; its choice
        // still counts against everyone else's.
        let (origin, chosen) = authority.map_or_else(
            || (0, MouseControl::ALL.to_vec()),
            |authority| (authority.origin, authority.chosen),
        );
        update_generation_state(state, |generation| {
            generation
                .mouse_choice_authority
                .admit(&key, origin, &chosen, &present);
        });
        let operation = runtime.request(PendingPointer::Change {
            request,
            key,
            settings: settings.clone(),
        });
        DesktopAction::ConfigurePointerDevices {
            request: operation,
            serial,
            configurations: vec![PointerDeviceConfiguration { device, settings }],
        }
    })
}

/// Only a receipt for the exact chosen map confirms durable preferences. The
/// hardware reading remains truthful even if the disk fails after application.
pub(super) fn mouse_preferences_saved(
    state: &mut DesktopState,
    saved: &serde_json::Value,
    error: Option<String>,
) -> DesktopAction {
    MOUSE.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let preferences = saved.get("mouse_devices").and_then(|value| {
            serde_json::from_value::<BTreeMap<String, PointerSettings>>(value.clone()).ok()
        });
        let current = persistent_state(state);
        let saved_state = serde_json::from_value::<PersistentState>(saved.clone()).ok();
        if preferences.as_ref() != Some(&current.mouse_devices)
            || saved_state.as_ref().is_none_or(|saved| {
                saved.mouse_identity_conflicts != current.mouse_identity_conflicts
                    || saved.mouse_identity_history_exhausted
                        != current.mouse_identity_history_exhausted
            })
        {
            return DesktopAction::None;
        }
        // This status migrates even when the requesting app or generation has
        // disappeared before its disk receipt arrives.
        update_generation_state(state, |generation| {
            generation.mouse_preferences_unsaved = error.is_some()
        });
        runtime.notice = error
            .as_ref()
            .map(|error| format!("Current settings are not confirmed saved. {error}"));
        let Some((request, chosen)) = runtime.saving.take() else {
            return DesktopAction::None;
        };
        if preferences.as_ref() != Some(&chosen) {
            runtime.saving = Some((request, chosen));
            return DesktopAction::None;
        }
        let action = match error {
            None => mouse_devices_reply(
                state,
                request,
                &runtime.inventory,
                mouse_notice(state, &runtime),
            ),
            Some(error) => mouse_unavailable(
                request,
                format!(
                    "Settings were applied for this session, but were not confirmed saved. {error}"
                ),
            ),
        };
        let action = if runtime.reconcile {
            desktop_actions([action, reconcile_mouse(state, &mut runtime)])
        } else {
            action
        };
        desktop_actions([action, answer_held(state, &mut runtime)])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{DesktopServiceProcess, PointerDeviceIdentity};

    fn state() -> DesktopState {
        MOUSE.with(|runtime| *runtime.borrow_mut() = MousePolicyRuntime::default());
        super::super::tests::desk_state()
    }
    #[test]
    fn pointer_device_sounds_ignore_initial_stale_and_truncated_inventories() {
        let mut state = state();
        super::super::tests::adopt_audible_event_theme();
        receive_pointer_devices(
            &mut state,
            None,
            inventory(vec![device(1, "one", None)]),
            None,
        );
        assert!(crate::sound::played().is_empty());
        let mut added = inventory(vec![device(1, "one", None), device(2, "two", None)]);
        added.serial = 2;
        receive_pointer_devices(&mut state, None, added.clone(), None);
        receive_pointer_devices(&mut state, None, inventory(vec![]), None);
        added.serial = 3;
        added.truncated = true;
        added.devices.clear();
        receive_pointer_devices(&mut state, None, added, None);
        assert_eq!(crate::sound::played(), ["device_connected"]);
        let mut complete = inventory(vec![device(1, "one", None)]);
        complete.serial = 4;
        receive_pointer_devices(&mut state, None, complete, None);
        let mut removed = inventory(vec![]);
        removed.serial = 5;
        receive_pointer_devices(&mut state, None, removed, None);
        assert_eq!(
            crate::sound::played(),
            ["device_connected", "device_removed"]
        );
    }

    fn device(id: u64, serial: &str, tap: Option<bool>) -> PointerDevice {
        let current = PointerSettings {
            enabled: tap.map(|_| true),
            wheel_scroll_factor: Some(1.0),
            speed: Some(0.0),
            // What this desktop's own pointer policy leaves every device on.
            acceleration: Some(PointerAccelerationProfile::Flat),
            left_handed: Some(false),
            natural_scroll: Some(false),
            tap,
            disable_while_typing: tap.map(|_| true),
        };
        PointerDevice {
            device: id,
            name: "Fixture pointer".into(),
            motion_observed: true,
            kind: if tap.is_some() {
                PointerDeviceKind::Touchpad
            } else {
                PointerDeviceKind::Mouse
            },
            identity: PointerDeviceIdentity {
                vendor: 12,
                product: 34,
                bus: "usb".into(),
                serial: serial.into(),
                port: "pci-usb-1".into(),
                interface: "0".into(),
            },
            defaults: current.clone(),
            current,
            configured: PointerSettings::default(),
            problem: None,
        }
    }
    fn inventory(devices: Vec<PointerDevice>) -> PointerDeviceInventory {
        PointerDeviceInventory {
            serial: 1,
            devices,
            truncated: false,
        }
    }
    fn call(state: &mut DesktopState, body: serde_json::Value) -> DesktopAction {
        handle_mouse_service_request(state, 77, serde_json::to_vec(&body).unwrap(), false)
    }
    fn set(state: &mut DesktopState, settings: PointerSettings) -> DesktopAction {
        call(
            state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"set","serial":1,"device":1,"settings":settings}),
        )
    }
    fn reply(action: DesktopAction) -> serde_json::Value {
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
            panic!("{action:?}")
        };
        serde_json::from_slice(&body).unwrap()
    }

    /// Wire contract shared with apps/settings/crates/input/src/mouse/service.rs.
    #[test]
    fn every_request_the_mouse_page_sends_is_decoded_as_the_request_it_is() {
        let decode = |body: &str| serde_json::from_str::<MouseRequest>(body).expect(body);
        assert!(matches!(
            decode(r#"{"operation":"query","service":"pointer_devices","version":3}"#),
            MouseRequest::Query { service, version } if service == "pointer_devices" && version == 3
        ));
        assert!(matches!(
            decode(
                r#"{"operation":"reset","service":"pointer_devices","version":3,"serial":4,"device":7}"#
            ),
            MouseRequest::Reset {
                serial: 4,
                device: 7,
                ..
            }
        ));
        let MouseRequest::Set {
            serial,
            device,
            settings,
            ..
        } = decode(concat!(
            r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"#,
            r#""device":7,"settings":{"speed":-0.5,"acceleration":"adaptive","#,
            r#""left_handed":true,"natural_scroll":null,"tap":null,"#,
            r#""disable_while_typing":null}}"#
        ))
        else {
            panic!("a set is a set")
        };
        assert_eq!((serial, device), (4, 7));
        assert_eq!(
            settings,
            PointerSettings {
                speed: Some(-0.5),
                acceleration: Some(PointerAccelerationProfile::Adaptive),
                left_handed: Some(true),
                ..PointerSettings::default()
            }
        );
        let MouseRequest::Set { settings, .. } = decode(
            r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"device":7,"settings":{"enabled":false}}"#,
        ) else {
            panic!("manual device request");
        };
        assert_eq!(settings.enabled, Some(false));
        assert!(settings.resolve(&PointerSettings::default()).is_err());
        let MouseRequest::Set { settings, .. } = decode(
            r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"device":7,"settings":{"wheel_scroll_factor":0.25}}"#,
        ) else {
            panic!("wheel amount request");
        };
        assert_eq!(settings.wheel_scroll_factor, Some(0.25));
        assert_eq!(settings.speed, None);
        assert!(settings.resolve(&PointerSettings::default()).is_err());
        let authority = |chosen: Vec<MouseControl>| ChoiceAuthority {
            origin: 9,
            since: 5,
            epoch: 11,
            chosen,
        };
        let MouseRequest::Reset {
            authority: Some(reset),
            ..
        } = decode(concat!(
            r#"{"operation":"reset","service":"pointer_devices","version":3,"serial":4,"device":7,"#,
            r#""authority":{"origin":9,"since":5,"epoch":11}}"#
        ))
        else {
            panic!("a reset with its authority");
        };
        assert_eq!(reset, authority(Vec::new()));
        let MouseRequest::Set {
            authority: Some(set),
            ..
        } = decode(concat!(
            r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"#,
            r#""device":7,"settings":{"speed":-0.5,"acceleration":"adaptive","#,
            r#""left_handed":true,"natural_scroll":null,"tap":null,"#,
            r#""disable_while_typing":null},"#,
            r#""authority":{"origin":9,"since":5,"epoch":11,"chosen":["left_handed"]}}"#
        ))
        else {
            panic!("a set with its authority");
        };
        assert_eq!(set, authority(vec![MouseControl::LeftHanded]));
        assert!(matches!(
            decode(r#"{"operation":"forget_history","service":"pointer_devices","version":3}"#),
            MouseRequest::ForgetHistory { service, version } if service == "pointer_devices" && version == 3
        ));
    }

    /// An older mouse page names no acceleration at all. Its request stays a
    /// request rather than becoming an answer nobody can read: the field it
    /// does not mention is the one it is leaving to this desktop.
    #[test]
    fn a_request_that_names_no_acceleration_leaves_it_to_the_desktop() {
        let MouseRequest::Set { settings, .. } = serde_json::from_str::<MouseRequest>(concat!(
            r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"#,
            r#""device":7,"settings":{"speed":-0.5,"left_handed":true}}"#
        ))
        .expect("a set without every field") else {
            panic!("a set is a set")
        };
        assert_eq!(settings.acceleration, None);
        assert_eq!(
            settings
                .resolve(&PointerSettings {
                    acceleration: Some(PointerAccelerationProfile::Flat),
                    speed: Some(0.0),
                    left_handed: Some(false),
                    ..PointerSettings::default()
                })
                .expect("a settled choice")
                .acceleration,
            Some(PointerAccelerationProfile::Flat)
        );
    }

    #[test]
    fn old_and_empty_profiles_keep_flat_neutral_policy_and_device_defaults() {
        let mut state = state();
        state.persistent_state = serde_json::json!({"hidden_bars":[]}).into();
        assert!(persistent_state(&state).mouse_devices.is_empty());
        assert_eq!(
            desktop_policy().pointer,
            PointerPolicy::Configured {
                profile: PointerAccelerationProfile::Flat,
                speed: 0.0
            }
        );
        for tap in [None, Some(false), Some(true)] {
            assert_eq!(
                receive_pointer_devices(
                    &mut state,
                    None,
                    inventory(vec![device(1, "one", tap)]),
                    None
                ),
                DesktopAction::None
            );
        }
        assert!(persistent_state(&state).mouse_devices.is_empty());
    }

    #[test]
    fn initialization_queries_once_and_restores_without_an_open_application() {
        let mut state = state();
        let target = device(1, "one", None);
        let choice = PointerSettings {
            speed: Some(-0.2),
            ..PointerSettings::default()
        };
        update_persistent_state(&mut state, |state| {
            state
                .mouse_devices
                .insert(pointer_key(&target).unwrap(), choice.clone());
        });
        let DesktopAction::QueryPointerDevices { request } = settle_mouse() else {
            panic!()
        };
        assert_eq!(settle_mouse(), DesktopAction::None);
        let action =
            receive_pointer_devices(&mut state, Some(request), inventory(vec![target]), None);
        let DesktopAction::ConfigurePointerDevices { configurations, .. } = action else {
            panic!()
        };
        assert_eq!(
            configurations,
            vec![PointerDeviceConfiguration {
                device: 1,
                settings: choice
            }]
        );
    }

    #[test]
    fn equally_named_devices_show_the_serial_that_distinguishes_their_preferences() {
        let state = state();
        let first = device(1, "mouse-one", None);
        let second = device(2, "mouse-two", None);
        assert_eq!(first.name, second.name);
        let result = reply(mouse_devices_reply(
            &state,
            77,
            &inventory(vec![first, second]),
            None,
        ));
        assert!(result["devices"][0]["association"]
            .as_str()
            .unwrap()
            .contains("Device serial: mouse-one"));
        assert!(result["devices"][1]["association"]
            .as_str()
            .unwrap()
            .contains("Device serial: mouse-two"));
    }

    #[test]
    fn open_refresh_and_lost_or_stale_replies_never_mutate_preferences() {
        let mut state = state();
        let before = state.persistent_state.encode();
        let query = call(
            &mut state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"query"}),
        );
        let DesktopAction::QueryPointerDevices { request } = query else {
            panic!("{query:?}");
        };
        let result = receive_pointer_devices(
            &mut state,
            Some(request),
            inventory(vec![device(1, "one", None)]),
            None,
        );
        assert_eq!(
            reply(result)["devices"][0]["current"]["tap"],
            serde_json::Value::Null
        );
        assert_eq!(state.persistent_state, before);
        assert_eq!(
            receive_pointer_devices(&mut state, Some(request), inventory(Vec::new()), None),
            DesktopAction::None
        );
        assert_eq!(state.persistent_state, before);
    }

    #[test]
    fn explicit_choices_are_isolated_and_saved_only_after_hardware_confirmation() {
        let mut state = state();
        let original = inventory(vec![device(1, "one", None), device(2, "two", Some(true))]);
        receive_pointer_devices(&mut state, None, original.clone(), None);
        let choice = PointerSettings {
            left_handed: Some(true),
            natural_scroll: Some(true),
            ..PointerSettings::default()
        };
        let action = set(&mut state, choice.clone());
        let DesktopAction::ConfigurePointerDevices {
            request,
            configurations,
            ..
        } = action
        else {
            panic!("{action:?}");
        };
        assert_eq!(
            configurations,
            vec![PointerDeviceConfiguration {
                device: 1,
                settings: choice.clone()
            }]
        );
        assert!(persistent_state(&state).mouse_devices.is_empty());
        let mut applied = original;
        applied.serial = 2;
        applied.devices[0].configured = choice.clone();
        applied.devices[0].current = choice.resolve(&applied.devices[0].defaults).unwrap();
        assert_eq!(
            receive_pointer_devices(&mut state, Some(request), applied.clone(), None),
            DesktopAction::None
        );
        let saved = state.persistent_state.encode();
        assert_eq!(persistent_state(&state).mouse_devices.len(), 1);
        assert_eq!(
            mouse_preferences_saved(&mut state, &serde_json::Value::Null, None),
            DesktopAction::None
        );
        assert_eq!(
            reply(mouse_preferences_saved(&mut state, &saved, None))["result"],
            "devices"
        );
        // The disk representation and a fresh process carry no enumeration IDs.
        let encoded = serde_json::to_vec(&saved).unwrap();
        let mut restarted = self::state();
        restarted.persistent_state = serde_json::from_slice(&encoded).unwrap();
        applied.devices[0].device = 97;
        applied.devices[0].name = "Renamed by a driver".into();
        applied.devices[0].identity.port = "another-usb-port".into();
        applied.devices[0].configured = PointerSettings::default();
        applied.devices.swap(0, 1);
        let action = receive_pointer_devices(&mut restarted, None, applied, None);
        let DesktopAction::ConfigurePointerDevices { configurations, .. } = action else {
            panic!("{action:?}");
        };
        assert_eq!(
            configurations,
            vec![PointerDeviceConfiguration {
                device: 97,
                settings: choice
            }]
        );
    }

    /// Guards against slow disk saves causing mid-change list queries (arriving mid-change or put
    /// to the broker just before) to report an unconfirmed save and trigger a refused retry; both
    /// wait for the settled list.
    #[test]
    fn questions_asked_while_a_change_is_carried_out_are_answered_once_it_is_saved() {
        let mut state = state();
        let original = inventory(vec![device(1, "one", None)]);
        receive_pointer_devices(&mut state, None, original.clone(), None);
        let ask = |state: &mut DesktopState, request: u64| {
            handle_mouse_service_request(
                state,
                request,
                serde_json::to_vec(
                    &serde_json::json!({"service":"pointer_devices","version":3,"operation":"query"}),
                )
                .unwrap(),
                false,
            )
        };
        let DesktopAction::QueryPointerDevices { request: earlier } = ask(&mut state, 76) else {
            panic!("nothing is changing yet, so the broker is asked");
        };
        let choice = PointerSettings {
            speed: Some(0.5),
            ..PointerSettings::default()
        };
        let DesktopAction::ConfigurePointerDevices { request, .. } =
            set(&mut state, choice.clone())
        else {
            panic!("the change is put to the hardware");
        };
        assert_eq!(
            receive_pointer_devices(&mut state, Some(earlier), original.clone(), None),
            DesktopAction::None,
            "a list read before the change began is not answered in the middle of it"
        );
        assert_eq!(ask(&mut state, 78), DesktopAction::None);
        let mut applied = original;
        applied.serial = 2;
        applied.devices[0].configured = choice.clone();
        applied.devices[0].current = choice.resolve(&applied.devices[0].defaults).unwrap();
        assert_eq!(
            receive_pointer_devices(&mut state, Some(request), applied, None),
            DesktopAction::None
        );
        assert_eq!(
            ask(&mut state, 79),
            DesktopAction::None,
            "a change being saved is still a change being carried out"
        );
        let saved = state.persistent_state.encode();
        let DesktopAction::Batch { actions } = mouse_preferences_saved(&mut state, &saved, None)
        else {
            panic!("the change and every question behind it are answered");
        };
        let answers = actions
            .into_iter()
            .map(|action| {
                let DesktopAction::AnswerDesktopServiceRequest { request, body } = action else {
                    panic!("{action:?}")
                };
                (
                    request,
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            answers.keys().copied().collect::<Vec<_>>(),
            [76, 77, 78, 79]
        );
        for answer in answers.values() {
            assert_eq!(answer["result"], "devices");
            assert_eq!(answer["serial"], 2, "the list the change left behind");
            assert_eq!(answer["devices"][0]["configured"]["speed"], 0.5);
            assert_eq!(
                answer["notice"],
                serde_json::Value::Null,
                "a save that finished is not an unconfirmed one"
            );
        }
        assert!(
            matches!(
                ask(&mut state, 80),
                DesktopAction::QueryPointerDevices { .. }
            ),
            "with nothing changing, a question goes straight to the broker again"
        );
    }

    #[test]
    fn ambiguous_devices_withdraw_overrides_and_never_cross_apply_them() {
        let mut state = state();
        let mut first = device(1, "duplicate", None);
        let key = pointer_key(&first).unwrap();
        let choice = PointerSettings {
            speed: Some(0.6),
            ..PointerSettings::default()
        };
        update_persistent_state(&mut state, |state| {
            state.mouse_devices.insert(key.clone(), choice.clone());
        });
        first.configured = choice;
        let second = device(2, "duplicate", None);
        let list = inventory(vec![first.clone(), second]);
        assert!(matching_problem(&persistent_state(&state), &list, &first)
            .unwrap()
            .contains("same identity"));
        let action = receive_pointer_devices(&mut state, None, list, None);
        let DesktopAction::ConfigurePointerDevices { configurations, .. } = action else {
            panic!("{action:?}");
        };
        assert_eq!(
            configurations,
            vec![PointerDeviceConfiguration {
                device: 1,
                settings: PointerSettings::default()
            }]
        );
        assert!(persistent_state(&state).mouse_devices.contains_key(&key));
    }

    #[test]
    fn failures_keep_preferences_and_unsupported_requests_never_reach_hardware() {
        let mut state = state();
        let list = inventory(vec![device(1, "one", None)]);
        receive_pointer_devices(&mut state, None, list.clone(), None);
        let refused = set(
            &mut state,
            PointerSettings {
                tap: Some(true),
                ..PointerSettings::default()
            },
        );
        assert_eq!(reply(refused)["result"], "unavailable");
        let change = set(
            &mut state,
            PointerSettings {
                speed: Some(0.3),
                ..PointerSettings::default()
            },
        );
        let DesktopAction::ConfigurePointerDevices { request, .. } = change else {
            panic!()
        };
        let result = receive_pointer_devices(
            &mut state,
            Some(request),
            list,
            Some("The change failed. Previous settings were restored.".into()),
        );
        assert_eq!(reply(result)["result"], "unavailable");
        assert!(persistent_state(&state).mouse_devices.is_empty());
    }

    #[test]
    fn temporarily_unplugged_devices_retain_their_choices() {
        let mut state = state();
        let key = pointer_key(&device(1, "one", None)).unwrap();
        update_persistent_state(&mut state, |state| {
            state.mouse_devices.insert(
                key.clone(),
                PointerSettings {
                    speed: Some(-0.3),
                    ..PointerSettings::default()
                },
            );
        });
        assert_eq!(
            receive_pointer_devices(&mut state, None, inventory(Vec::new()), None),
            DesktopAction::None
        );
        assert!(persistent_state(&state).mouse_devices.contains_key(&key));
        let restored: PersistentState =
            serde_json::from_value(state.persistent_state.encode()).unwrap();
        validate_mouse_preferences(&restored.mouse_devices).unwrap();
    }

    #[test]
    fn removing_one_identical_device_and_restarting_never_transfers_its_preferences() {
        let mut state = state();
        let one = device(1, "duplicate", None);
        let two = device(2, "duplicate", None);
        update_persistent_state(&mut state, |state| {
            state.mouse_devices.insert(
                pointer_key(&one).unwrap(),
                PointerSettings {
                    left_handed: Some(true),
                    ..PointerSettings::default()
                },
            );
        });
        receive_pointer_devices(&mut state, None, inventory(vec![one, two.clone()]), None);
        let saved = state.persistent_state.encode();
        let mut restarted = self::state();
        restarted.persistent_state =
            serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            receive_pointer_devices(&mut restarted, None, inventory(vec![two.clone()]), None),
            DesktopAction::None
        );
        assert!(matching_problem(
            &persistent_state(&restarted),
            &inventory(vec![two.clone()]),
            &two
        )
        .unwrap()
        .contains("only one is connected"));
        assert_eq!(persistent_state(&restarted).mouse_devices.len(), 1);
        validate_mouse_identity_history(&persistent_state(&restarted)).unwrap();
    }

    #[test]
    fn devices_sharing_a_serial_can_keep_separate_physical_connection_choices() {
        let mut state = state();
        let one = device(1, "duplicate", None);
        let mut two = device(2, "duplicate", None);
        two.identity.port = "pci-usb-2".into();
        let list = inventory(vec![one.clone(), two.clone()]);
        receive_pointer_devices(&mut state, None, list.clone(), None);
        let mut preferences = owned_persistent_state(&state);
        let first_key = preference_key(&preferences, &one).unwrap();
        let second_key = preference_key(&preferences, &two).unwrap();
        assert_ne!(first_key, second_key);
        assert!(matching_problem(&preferences, &list, &one).is_none());
        let choice = PointerSettings {
            natural_scroll: Some(true),
            ..PointerSettings::default()
        };
        preferences.mouse_devices.insert(first_key, choice.clone());
        update_persistent_state(&mut state, |state| *state = preferences);
        let stored = state.persistent_state.encode();
        let mut restarted = self::state();
        restarted.persistent_state = stored.into();
        assert_eq!(
            receive_pointer_devices(&mut restarted, None, inventory(vec![two.clone()]), None),
            DesktopAction::None
        );
        two.device = 92;
        let mut one = one;
        one.device = 97;
        let action = receive_pointer_devices(&mut restarted, None, inventory(vec![two, one]), None);
        let DesktopAction::ConfigurePointerDevices { configurations, .. } = action else {
            panic!()
        };
        assert_eq!(
            configurations,
            vec![PointerDeviceConfiguration {
                device: 97,
                settings: choice
            }]
        );
    }

    /// Two pointer nodes of one USB interface, as a gadget that re-enumerates
    /// with a fresh serial produces: both report one identity and connection.
    fn colliding_pair(round: u64) -> [PointerDevice; 2] {
        let serial = format!("gadget-{round}");
        [
            device(1000 + 2 * round, &serial, None),
            device(1001 + 2 * round, &serial, None),
        ]
    }

    fn forget_history(state: &mut DesktopState) -> DesktopAction {
        call(
            state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"forget_history"}),
        )
    }

    #[test]
    fn a_full_identity_history_never_switches_off_every_device() {
        let mut state = state();
        let mut mine = device(1, "mine", None);
        let choice = PointerSettings {
            left_handed: Some(true),
            ..PointerSettings::default()
        };
        update_persistent_state(&mut state, |state| {
            state
                .mouse_devices
                .insert(pointer_key(&mine).unwrap(), choice.clone());
        });
        mine.configured = choice.clone();
        // Two identical mice that stay connected the whole time: their
        // collision is the oldest entry, and it must outlive the flood.
        let mut twins = [device(2, "twin", None), device(3, "twin", None)];
        twins[1].identity.port = "pci-usb-2".into();
        let twin_key = pointer_key(&twins[0]).unwrap();
        let mut serial = 1;
        let mut arrive = |state: &mut DesktopState, extra: &[PointerDevice]| {
            serial += 1;
            let mut list = inventory([&[mine.clone()][..], &twins[..], extra].concat());
            list.serial = serial;
            let action = receive_pointer_devices(state, None, list.clone(), None);
            (action, list)
        };
        arrive(&mut state, &[]);
        assert_eq!(
            persistent_state(&state).mouse_identity_conflicts,
            std::slice::from_ref(&twin_key)
        );
        // Each round leaves two keys behind: the shared serial and then its
        // shared connection. Forty rounds are far past the bound.
        for round in 0..40 {
            let (action, list) = arrive(&mut state, &colliding_pair(round));
            let preferences = persistent_state(&state);
            assert!(!preferences.mouse_identity_history_exhausted);
            assert!(preferences.mouse_identity_conflicts.len() <= MAX_POINTER_DEVICES);
            assert!(
                matching_problem(&preferences, &list, &mine).is_none(),
                "round {round}: {:?}",
                matching_problem(&preferences, &list, &mine)
            );
            let actions = match action {
                DesktopAction::Batch { actions } => actions,
                action => vec![action],
            };
            for action in actions {
                if let DesktopAction::ConfigurePointerDevices { configurations, .. } = action {
                    assert!(
                        configurations.iter().all(|entry| entry.device != 1),
                        "round {round} withdrew the person's own choices: {configurations:?}"
                    );
                }
            }
        }
        let preferences = persistent_state(&state);
        assert_eq!(
            preferences.mouse_identity_conflicts.len(),
            MAX_POINTER_DEVICES
        );
        assert_eq!(
            preferences.mouse_identity_conflicts[0], twin_key,
            "a connected collision is never the one forgotten"
        );
        let newest = pointer_key(&colliding_pair(39)[0]).unwrap();
        let oldest = pointer_key(&colliding_pair(0)[0]).unwrap();
        assert!(preferences.mouse_identity_conflicts.contains(&newest));
        assert!(!preferences.mouse_identity_conflicts.contains(&oldest));
        validate_mouse_identity_history(&preferences).unwrap();

        // With an incomplete list nothing is known to be disconnected, so
        // only the new collision goes unremembered.
        let before = preferences.mouse_identity_conflicts.clone();
        let mut truncated = inventory([&[mine.clone()][..], &colliding_pair(99)[..]].concat());
        truncated.serial = 1000;
        truncated.truncated = true;
        receive_pointer_devices(&mut state, None, truncated, None);
        let preferences = persistent_state(&state);
        assert_eq!(preferences.mouse_identity_conflicts, before);
        assert!(!preferences.mouse_identity_history_exhausted);
    }

    #[test]
    fn forgetting_the_history_repairs_a_state_an_earlier_desktop_saved() {
        let mut state = state();
        let mine = device(1, "mine", None);
        let choice = PointerSettings {
            speed: Some(-0.4),
            ..PointerSettings::default()
        };
        let gone = pointer_key(&device(9, "long-gone", None)).unwrap();
        update_persistent_state(&mut state, |state| {
            state
                .mouse_devices
                .insert(pointer_key(&mine).unwrap(), choice.clone());
            state.mouse_identity_conflicts = vec![gone.clone()];
            state.mouse_identity_history_exhausted = true;
        });
        let list = inventory(vec![mine.clone()]);
        let action = receive_pointer_devices(&mut state, None, list.clone(), None);
        assert_eq!(
            action,
            DesktopAction::None,
            "the saved mark still refuses the device until it is forgotten"
        );
        let DesktopAction::QueryPointerDevices { request } = call(
            &mut state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"query"}),
        ) else {
            panic!()
        };
        let before = reply(receive_pointer_devices(
            &mut state,
            Some(request),
            list.clone(),
            None,
        ));
        assert_eq!(before["history"], true);
        assert_eq!(before["devices"][0]["forgettable"], true);
        assert!(before["devices"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("Forget device history"));

        assert_eq!(forget_history(&mut state), DesktopAction::None);
        let preferences = persistent_state(&state);
        assert!(preferences.mouse_identity_conflicts.is_empty());
        assert!(!preferences.mouse_identity_history_exhausted);
        assert!(generation_state(&state).mouse_preferences_unsaved);
        let saved = state.persistent_state.encode();
        let DesktopAction::Batch { actions } = mouse_preferences_saved(&mut state, &saved, None)
        else {
            panic!()
        };
        let answer = reply(actions[0].clone());
        assert_eq!(answer["history"], false);
        assert!(answer["devices"][0]["problem"].is_null());
        assert_eq!(answer["devices"][0]["forgettable"], false);
        let DesktopAction::ConfigurePointerDevices {
            request,
            configurations,
            ..
        } = &actions[1]
        else {
            panic!("{actions:?}")
        };
        assert_eq!(
            configurations,
            &[PointerDeviceConfiguration {
                device: 1,
                settings: choice,
            }],
            "the device takes its saved choices again"
        );
        assert!(!generation_state(&state).mouse_preferences_unsaved);
        receive_pointer_devices(&mut state, Some(*request), list, None);

        // Nothing left to forget is answered at once.
        assert_eq!(reply(forget_history(&mut state))["result"], "devices");
    }

    #[test]
    fn forgetting_the_history_keeps_collisions_that_are_connected_now() {
        let mut state = state();
        let twins = [device(2, "twin", None), device(3, "twin", None)];
        // A device without a connection identity, refused only because its
        // serial was once seen shared.
        let mut lone = device(4, "seen-twice", None);
        lone.identity.port = String::new();
        update_persistent_state(&mut state, |state| {
            state.mouse_identity_conflicts = vec![pointer_key(&lone).unwrap()];
        });
        let list = inventory(vec![twins[0].clone(), twins[1].clone(), lone.clone()]);
        receive_pointer_devices(&mut state, None, list.clone(), None);
        let answer = reply(mouse_devices_reply(&state, 77, &list, None));
        assert_eq!(answer["devices"][0]["forgettable"], false, "{answer}");
        assert_eq!(answer["devices"][2]["forgettable"], true, "{answer}");
        assert_eq!(forget_history(&mut state), DesktopAction::None);
        let preferences = persistent_state(&state);
        assert!(preferences
            .mouse_identity_conflicts
            .contains(&pointer_key(&twins[0]).unwrap()));
        assert!(matching_problem(&preferences, &list, &lone).is_none());
        assert!(matching_problem(&preferences, &list, &twins[0]).is_some());
    }

    #[test]
    fn a_duplicated_history_entry_is_not_a_valid_saved_state() {
        let mut preferences = PersistentState {
            mouse_identity_conflicts: vec!["a".into(), "a".into()],
            ..PersistentState::default()
        };
        assert!(validate_mouse_identity_history(&preferences).is_err());
        preferences.mouse_identity_conflicts.pop();
        validate_mouse_identity_history(&preferences).unwrap();
    }

    #[test]
    fn the_authenticated_application_boundary_and_wire_version_are_required() {
        let mut state = state();
        for (application, source, version, descriptor, accepted) in [
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                MOUSE_SERVICE_VERSION,
                false,
                true,
            ),
            (
                "file-explorer",
                DesktopServiceRequestSource::Application,
                MOUSE_SERVICE_VERSION,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::ActiveDesktop,
                MOUSE_SERVICE_VERSION,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                1,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                2,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                MOUSE_SERVICE_VERSION,
                true,
                false,
            ),
        ] {
            let action = handle_desktop_service_request(
                &mut state, 77, source, application.to_owned(),
                DesktopApplicationInstance::Launch { serial: 4 },
                DesktopServiceOrigin { installed_program: Default::default(), confined_application: None,
                    peer: DesktopServiceProcess { pid: 5310, start_ticks: 53_100, program: "/opt/fixture/pointer-app".into() },
                    delegated: None, bus_application_id: None, service_context: Default::default(),
                },
                serde_json::to_vec(&serde_json::json!({"operation":"query","service":"pointer_devices","version":version})).unwrap(),
                descriptor,
            );
            assert_eq!(
                matches!(action, DesktopAction::QueryPointerDevices { .. }),
                accepted,
                "{action:?}"
            );
        }
        for version in [1, 2] {
            let old_writer = call(
                &mut state,
                serde_json::json!({
                    "service":"pointer_devices", "version":version, "operation":"set",
                    "serial":1, "device":1, "settings":{"speed":0.5}
                }),
            );
            assert_eq!(
                reply(old_writer)["result"],
                "unavailable",
                "an old full-map writer cannot drop enabled state or wheel amount"
            );
        }
        assert!(persistent_state(&state).mouse_devices.is_empty());
    }

    #[test]
    fn a_replug_during_a_save_waits_and_then_restores_without_an_app_query() {
        let mut state = state();
        let original = inventory(vec![device(1, "one", None)]);
        receive_pointer_devices(&mut state, None, original.clone(), None);
        let choice = PointerSettings {
            wheel_scroll_factor: Some(0.25),
            speed: Some(0.2),
            ..PointerSettings::default()
        };
        let DesktopAction::ConfigurePointerDevices { request, .. } =
            set(&mut state, choice.clone())
        else {
            panic!()
        };
        let mut applied = original;
        applied.serial = 2;
        applied.devices[0].configured = choice.clone();
        applied.devices[0].current = choice.resolve(&applied.devices[0].defaults).unwrap();
        receive_pointer_devices(&mut state, Some(request), applied, None);
        assert!(generation_state(&state).mouse_preferences_unsaved);
        let mut replugged = inventory(vec![device(92, "one", None)]);
        replugged.serial = 4;
        assert_eq!(
            receive_pointer_devices(&mut state, None, replugged, None),
            DesktopAction::None
        );
        let saved = state.persistent_state.encode();
        let DesktopAction::Batch { actions } = mouse_preferences_saved(&mut state, &saved, None)
        else {
            panic!()
        };
        assert!(matches!(
            &actions[0],
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        let DesktopAction::ConfigurePointerDevices {
            configurations,
            serial,
            ..
        } = &actions[1]
        else {
            panic!()
        };
        assert_eq!(*serial, 4);
        assert_eq!(
            configurations,
            &[PointerDeviceConfiguration {
                device: 92,
                settings: choice
            }]
        );
        assert!(!generation_state(&state).mouse_preferences_unsaved);
    }

    #[test]
    fn a_failed_save_remains_truthful_across_reload_and_a_confirmed_retry_clears_it() {
        let mut state = state();
        let original = inventory(vec![device(1, "one", None)]);
        receive_pointer_devices(&mut state, None, original.clone(), None);
        let choice = PointerSettings {
            wheel_scroll_factor: Some(0.25),
            left_handed: Some(true),
            ..PointerSettings::default()
        };
        let DesktopAction::ConfigurePointerDevices { request, .. } =
            set(&mut state, choice.clone())
        else {
            panic!()
        };
        let mut applied = original;
        applied.serial = 2;
        applied.devices[0].configured = choice.clone();
        applied.devices[0].current = choice.resolve(&applied.devices[0].defaults).unwrap();
        receive_pointer_devices(&mut state, Some(request), applied.clone(), None);
        let saved = state.persistent_state.encode();
        let result = reply(mouse_preferences_saved(
            &mut state,
            &saved,
            Some("Disk is full.".into()),
        ));
        assert!(result["reason"]
            .as_str()
            .unwrap()
            .contains("applied for this session"));
        let migrated = serde_json::to_vec(&state).unwrap();
        MOUSE.with(|runtime| *runtime.borrow_mut() = MousePolicyRuntime::default());
        state = serde_json::from_slice(&migrated).unwrap();
        receive_pointer_devices(&mut state, None, applied.clone(), None);
        assert!(generation_state(&state).mouse_preferences_unsaved);
        let request = call(
            &mut state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"query"}),
        );
        let DesktopAction::QueryPointerDevices { request } = request else {
            panic!()
        };
        let response = reply(receive_pointer_devices(
            &mut state,
            Some(request),
            applied.clone(),
            None,
        ));
        assert_eq!(response["unsaved"], true);
        assert!(response["notice"]
            .as_str()
            .unwrap()
            .contains("not confirmed saved"));
        let request = call(
            &mut state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"set","serial":2,"device":1,"settings":choice}),
        );
        let DesktopAction::ConfigurePointerDevices { request, .. } = request else {
            panic!()
        };
        assert_eq!(
            receive_pointer_devices(&mut state, Some(request), applied, None),
            DesktopAction::SavePersistentState { request: None }
        );
        let confirmed = reply(mouse_preferences_saved(&mut state, &saved, None));
        assert_eq!(confirmed["result"], "devices");
        assert_eq!(confirmed["unsaved"], false);
        assert!(!generation_state(&state).mouse_preferences_unsaved);
    }

    /// Verifies multi-window choice authority: a stale retry on a superseded control is retired,
    /// unrelated controls merge, self-retries and no-op choices still count, legacy Settings
    /// without authority still counts, and a new epoch rejects prior counts.
    #[test]
    fn a_choice_another_window_made_later_retires_an_older_retry() {
        const A: u64 = 1;
        const B: u64 = 2;
        let mut state = state();
        let mut current = inventory(vec![device(1, "one", Some(true))]);
        receive_pointer_devices(&mut state, None, current.clone(), None);
        let DesktopAction::QueryPointerDevices { request } = call(
            &mut state,
            serde_json::json!({"service":"pointer_devices","version":3,"operation":"query"}),
        ) else {
            panic!()
        };
        let listed = reply(receive_pointer_devices(
            &mut state,
            Some(request),
            current.clone(),
            None,
        ));
        assert_eq!(listed["choices"], 0);
        let epoch = listed["epoch"].as_u64().unwrap();
        assert_ne!(epoch, 0);
        let choose = |state: &mut DesktopState,
                      serial: u64,
                      settings: &PointerSettings,
                      authority: Option<(u64, u64, u64, &str)>| {
            let mut body = serde_json::json!({
                "service":"pointer_devices","version":3,"operation":"set",
                "serial":serial,"device":1,"settings":settings,
            });
            if let Some((origin, since, epoch, control)) = authority {
                body["authority"] = serde_json::json!({
                    "origin":origin,"since":since,"epoch":epoch,"chosen":[control],
                });
            }
            call(state, body)
        };
        let carry_out = |state: &mut DesktopState,
                         current: &mut PointerDeviceInventory,
                         action: DesktopAction,
                         settings: &PointerSettings| {
            let DesktopAction::ConfigurePointerDevices { request, .. } = action else {
                panic!("{action:?}");
            };
            current.serial += 1;
            current.devices[0].configured = settings.clone();
            current.devices[0].current = settings.resolve(&current.devices[0].defaults).unwrap();
            let action = receive_pointer_devices(state, Some(request), current.clone(), None);
            if action != DesktopAction::None {
                return reply(action);
            }
            let saved = state.persistent_state.encode();
            reply(mouse_preferences_saved(state, &saved, None))
        };
        let b_speed = PointerSettings {
            speed: Some(0.5),
            ..PointerSettings::default()
        };
        let action = choose(&mut state, 1, &b_speed, Some((B, 0, epoch, "speed")));
        let answer = carry_out(&mut state, &mut current, action, &b_speed);
        assert_eq!(answer["choices"], 1);
        let a_speed = PointerSettings {
            speed: Some(-0.5),
            ..PointerSettings::default()
        };
        let retired = choose(&mut state, 2, &a_speed, Some((A, 0, epoch, "speed")));
        assert_eq!(reply(retired)["result"], "superseded");
        assert_eq!(
            persistent_state(&state).mouse_devices.values().next(),
            Some(&b_speed),
            "B's later speed stands"
        );
        let migrated: DesktopState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            generation_state(&migrated).mouse_choice_authority,
            generation_state(&state).mouse_choice_authority,
            "the record survives a reload"
        );
        let a_tap = PointerSettings {
            tap: Some(false),
            ..b_speed.clone()
        };
        let action = choose(&mut state, 2, &a_tap, Some((A, 0, epoch, "tap")));
        let answer = carry_out(&mut state, &mut current, action, &a_tap);
        assert_eq!(answer["choices"], 2);
        // B's own earlier speed choice does not count against B, and B
        // choosing the speed that already stands is still a choice.
        let action = choose(&mut state, 3, &a_tap, Some((B, 0, epoch, "speed")));
        assert!(
            matches!(action, DesktopAction::ConfigurePointerDevices { .. }),
            "{action:?}"
        );
        let answer = carry_out(&mut state, &mut current, action, &a_tap);
        assert_eq!(answer["choices"], 3);
        let retired = choose(&mut state, 4, &a_speed, Some((A, 2, epoch, "speed")));
        assert_eq!(reply(retired)["result"], "superseded");
        let retired = choose(&mut state, 4, &a_speed, Some((A, 3, epoch ^ 1, "speed")));
        assert_eq!(reply(retired)["result"], "superseded");
        let action = choose(&mut state, 4, &a_speed, None);
        carry_out(&mut state, &mut current, action, &a_speed);
        let retired = choose(&mut state, 5, &b_speed, Some((B, 3, epoch, "speed")));
        assert_eq!(reply(retired)["result"], "superseded");
        let action = choose(&mut state, 5, &b_speed, Some((B, 4, epoch, "speed")));
        assert!(
            matches!(action, DesktopAction::ConfigurePointerDevices { .. }),
            "{action:?}"
        );
    }
}
