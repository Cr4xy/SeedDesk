//! Generation-owned tablet settings: hardware inventory is ephemeral, only
//! confirmed configured overrides belong in durable desktop preferences.
use super::*;
use seeddesk_core::desktop_protocol::{
    TabletConfigurationOutcome, TabletDevice, TabletDeviceConfiguration, TabletDeviceInventory,
    TabletDevicesEvent, TabletInputAction, TabletOutput, TabletSettings, MAX_TABLET_DEVICES,
};

const TABLET_SERVICE: &str = "tablet_devices";
const TABLET_VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum TabletRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
        settings: TabletSettings,
    },
    Reset {
        service: String,
        version: u32,
        serial: u64,
        device: u64,
    },
}

#[derive(Clone, Debug, Serialize)]
struct TabletDeviceView {
    device: u64,
    name: String,
    size_mm: Option<Point>,
    association: &'static str,
    defaults: TabletSettings,
    current: TabletSettings,
    configured: TabletSettings,
    problem: Option<String>,
    problem_code: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum TabletReply {
    Devices {
        version: u32,
        serial: u64,
        devices: Vec<TabletDeviceView>,
        tools: Vec<seeddesk_core::desktop_protocol::DesktopTabletTool>,
        outputs: Vec<String>,
        truncated: bool,
        outcome: Option<TabletConfigurationOutcome>,
        notice: Option<String>,
        notice_code: Option<&'static str>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug)]
enum PendingTablet {
    Restore,
    Query(u64),
    Change {
        service: u64,
        key: String,
        device: u64,
        settings: TabletSettings,
    },
    Reconcile(Vec<(u64, String, TabletSettings)>),
}

#[derive(Default)]
pub(super) struct TabletModel {
    started: bool,
    outputs: Vec<String>,
    sequence: u32,
    inventory: TabletDeviceInventory,
    pending: BTreeMap<u64, PendingTablet>,
    saving: Option<(u64, BTreeMap<String, TabletSettings>)>,
    held: Vec<u64>,
    reconcile: bool,
    notice: Option<String>,
    notice_code: Option<&'static str>,
    // A hotplug observation does not write preferences merely to remember it.
    conflicts: BTreeSet<String>,
    reconciled: BTreeSet<(u64, String)>,
    restore_failures: BTreeSet<String>,
}
thread_local! { static TABLETS: RefCell<TabletModel> = RefCell::new(TabletModel::default()); }

fn tablet_key(device: &TabletDevice) -> Option<String> {
    let id = &device.identity;
    if id.serial.is_empty() && id.port.is_empty() {
        return None;
    }
    // Include the physical connection whenever supplied. Identical serials on
    // two ports never share a preference; a replug remains explicitly labelled.
    serde_json::to_string(&(
        id.vendor,
        id.product,
        &id.bus,
        &id.interface,
        &id.serial,
        &id.port,
    ))
    .ok()
    .filter(|key| key.len() <= 1024)
}

pub(super) fn validate_tablet_preferences(
    preferences: &BTreeMap<String, TabletSettings>,
) -> Result<()> {
    if preferences.len() > MAX_TABLET_DEVICES {
        bail!("too many saved tablets");
    }
    for (key, settings) in preferences {
        if key.is_empty() || key.len() > 1024 {
            bail!("invalid saved tablet identity");
        }
        settings.validate()?;
    }
    Ok(())
}

impl TabletModel {
    fn request(&mut self, pending: PendingTablet) -> u64 {
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("tablet request sequence exhausted");
        let request = (u64::from(std::process::id()) << 32) | u64::from(self.sequence);
        self.pending.insert(request, pending);
        request
    }
    fn changing(&self) -> bool {
        self.saving.is_some()
            || self
                .pending
                .values()
                .any(|pending| !matches!(pending, PendingTablet::Query(_)))
    }
    fn problem(&self, device: &TabletDevice) -> Option<String> {
        if device.problem.is_some() {
            return device.problem.clone();
        }
        if self.inventory.truncated {
            return Some(
                "The tablet list is incomplete. Disconnect some devices and refresh.".into(),
            );
        }
        let Some(key) = tablet_key(device) else {
            return Some(
                "This tablet has no stable identity. Its preferences cannot be saved safely."
                    .into(),
            );
        };
        if self.conflicts.contains(&key)
            || self
                .inventory
                .devices
                .iter()
                .filter(|other| tablet_key(other).as_ref() == Some(&key))
                .count()
                != 1
        {
            return Some("These tablets report the same identity and connection. Separate preferences cannot be matched safely.".into());
        }
        None
    }
    fn problem_code(&self, device: &TabletDevice) -> Option<&'static str> {
        if device.problem.is_some() {
            return Some("hardware_problem");
        }
        if self.inventory.truncated {
            return Some("incomplete");
        }
        let Some(key) = tablet_key(device) else {
            return Some("identity_missing");
        };
        if self.conflicts.contains(&key)
            || self
                .inventory
                .devices
                .iter()
                .filter(|other| tablet_key(other).as_ref() == Some(&key))
                .count()
                != 1
        {
            return Some("identity_duplicate");
        }
        None
    }
    fn observe(&mut self, inventory: TabletDeviceInventory) {
        if inventory.serial < self.inventory.serial {
            return;
        }
        for device in &inventory.devices {
            if let Some(key) = tablet_key(device) {
                if inventory
                    .devices
                    .iter()
                    .filter(|other| tablet_key(other).as_ref() == Some(&key))
                    .count()
                    > 1
                    && self.conflicts.len() < MAX_TABLET_DEVICES
                {
                    self.conflicts.insert(key);
                }
            }
        }
        let reconciled_before = self.reconciled.len();
        self.reconciled.retain(|(connection, key)| {
            inventory
                .devices
                .iter()
                .find(|device| {
                    device.device == *connection && tablet_key(device).as_ref() == Some(key)
                })
                .is_some_and(|device| {
                    self.inventory.devices.iter().any(|previous| {
                        previous.device == *connection
                            && previous.defaults == device.defaults
                            && tablet_key(previous).as_ref() == Some(key)
                    })
                })
        });
        if self.reconciled.len() != reconciled_before {
            self.reconcile = true;
        }
        self.inventory = inventory;
    }
    fn reply(
        &self,
        state: &DesktopState,
        request: u64,
        outcome: Option<TabletConfigurationOutcome>,
    ) -> DesktopAction {
        let notice = if generation_state(state).tablet_preferences_unsaved {
            Some(
                "Current tablet settings are not confirmed saved. Retry the change to save them."
                    .into(),
            )
        } else {
            self.notice.clone()
        };
        tablet_reply(
            request,
            TabletReply::Devices {
                version: TABLET_VERSION,
                serial: self.inventory.serial,
                devices: self
                    .inventory
                    .devices
                    .iter()
                    .map(|device| TabletDeviceView {
                        device: device.device,
                        name: device.name.clone(),
                        size_mm: device.size_mm,
                        association: if device.identity.port.is_empty() {
                            "serial"
                        } else {
                            "connection"
                        },
                        defaults: device.defaults.clone(),
                        current: device.current.clone(),
                        configured: device.configured.clone(),
                        problem: self.problem(device),
                        problem_code: self.problem_code(device),
                    })
                    .collect(),
                tools: self.inventory.tools.clone(),
                outputs: state
                    .displays
                    .iter()
                    .map(|display| display.name.clone())
                    .collect(),
                truncated: self.inventory.truncated,
                outcome,
                notice,
                notice_code: if generation_state(state).tablet_preferences_unsaved {
                    Some("unsaved")
                } else {
                    self.notice_code
                },
            },
        )
    }
    fn restore(&mut self, state: &DesktopState) -> DesktopAction {
        if !self.reconcile || self.changing() {
            return DesktopAction::None;
        }
        self.reconcile = false;
        let preferences = persistent_state(state);
        self.restore_failures
            .retain(|key| preferences.tablet_devices.contains_key(key));
        let mut configurations = Vec::new();
        for device in &self.inventory.devices {
            if self.problem(device).is_some() {
                continue;
            }
            let key = tablet_key(device).expect("matched identity");
            if self.reconciled.contains(&(device.device, key.clone())) {
                continue;
            }
            let Some(settings) = preferences.tablet_devices.get(&key) else {
                continue;
            };
            // A stale display association or unsupported new connection stays
            // saved, but cannot be silently substituted with another output.
            if settings.resolve(&device.defaults).is_err() || !output_available(state, settings) {
                self.notice = Some(
                    "Saved tablet settings cannot be restored on the connected tablet or display."
                        .into(),
                );
                self.notice_code = Some("restore_failed");
                self.restore_failures.insert(key.clone());
                self.reconciled.insert((device.device, key));
                continue;
            }
            self.reconciled.insert((device.device, key));
            if device.configured != *settings {
                configurations.push(TabletDeviceConfiguration {
                    device: device.device,
                    settings: settings.clone(),
                });
            }
        }
        if configurations.is_empty() {
            return DesktopAction::None;
        }
        let targets = configurations
            .iter()
            .map(|configuration| {
                let device = self
                    .inventory
                    .devices
                    .iter()
                    .find(|device| device.device == configuration.device)
                    .expect("live restore target");
                (
                    configuration.device,
                    tablet_key(device).expect("stable restore identity"),
                    configuration.settings.clone(),
                )
            })
            .collect();
        let request = self.request(PendingTablet::Reconcile(targets));
        DesktopAction::TabletInput {
            input: TabletInputAction::Configure {
                request,
                serial: self.inventory.serial,
                configurations,
            },
        }
    }
    fn answer_held(&mut self, state: &DesktopState) -> DesktopAction {
        if self.changing() {
            return DesktopAction::None;
        }
        let held = std::mem::take(&mut self.held);
        desktop_actions(
            held.into_iter()
                .map(|request| self.reply(state, request, None)),
        )
    }
}

fn output_available(state: &DesktopState, settings: &TabletSettings) -> bool {
    match &settings.output {
        Some(TabletOutput::Display { name }) => {
            state.displays.iter().any(|display| display.name == *name)
        }
        _ => true,
    }
}
fn tablet_reply(request: u64, reply: TabletReply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(&reply).expect("bounded tablet reply"),
    }
}
fn tablet_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    tablet_reply(
        request,
        TabletReply::Unavailable {
            version: TABLET_VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn settle_tablets(state: &DesktopState) -> DesktopAction {
    TABLETS.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let outputs: Vec<_> = state
            .displays
            .iter()
            .map(|display| display.name.clone())
            .collect();
        if outputs != runtime.outputs {
            runtime.outputs = outputs;
            runtime.reconciled.clear();
            runtime.reconcile = true;
        }
        if runtime.started {
            return runtime.restore(state);
        }
        runtime.started = true;
        let request = runtime.request(PendingTablet::Restore);
        DesktopAction::TabletInput {
            input: TabletInputAction::Query { request },
        }
    })
}

pub(super) fn receive_tablet_devices(
    state: &mut DesktopState,
    event: TabletDevicesEvent,
) -> DesktopAction {
    TABLETS.with(|runtime| receive(state, &mut runtime.borrow_mut(), event))
}
fn receive(
    state: &mut DesktopState,
    runtime: &mut TabletModel,
    event: TabletDevicesEvent,
) -> DesktopAction {
    if event.validate().is_err() {
        return DesktopAction::None;
    }
    let pending = event
        .request
        .and_then(|request| runtime.pending.remove(&request));
    if event.request.is_some() && pending.is_none() {
        return DesktopAction::None;
    }
    let obsolete = event.inventory.serial < runtime.inventory.serial;
    runtime.observe(event.inventory);
    let failed = event.error.is_some()
        || event
            .outcome
            .is_some_and(|outcome| outcome != TabletConfigurationOutcome::Applied);
    let action = match pending {
        Some(PendingTablet::Query(service)) => {
            if failed {
                tablet_unavailable(
                    service,
                    event.error.unwrap_or_else(|| {
                        "The tablet list could not be read. Refresh and try again.".into()
                    }),
                )
            } else if runtime.changing() {
                runtime.held.push(service);
                DesktopAction::None
            } else {
                runtime.reply(state, service, None)
            }
        }
        Some(PendingTablet::Change {
            service,
            key,
            device,
            settings,
        }) => {
            let confirmed = !failed
                && !obsolete
                && event.outcome == Some(TabletConfigurationOutcome::Applied)
                && runtime.inventory.devices.iter().any(|entry| {
                    entry.device == device
                        && tablet_key(entry).as_ref() == Some(&key)
                        && entry.problem.is_none()
                        && entry.configured == settings
                        && settings.resolve(&entry.defaults).ok().as_ref() == Some(&entry.current)
                });
            if !confirmed {
                runtime.notice_code = Some("unconfirmed");
                runtime.notice = Some(event.error.unwrap_or_else(|| "Tablet settings were not confirmed. Refresh to see what is currently in use.".into()));
                runtime.reply(
                    state,
                    service,
                    match event.outcome {
                        None | Some(TabletConfigurationOutcome::Applied) => {
                            Some(TabletConfigurationOutcome::ApplyFailed)
                        }
                        outcome => outcome,
                    },
                )
            } else {
                let unchanged = persistent_state(state)
                    .tablet_devices
                    .get(&key)
                    .cloned()
                    .unwrap_or_default()
                    == settings;
                update_persistent_state(state, |preferences| {
                    if settings == TabletSettings::default() {
                        preferences.tablet_devices.remove(&key);
                    } else {
                        preferences.tablet_devices.insert(key, settings);
                    }
                });
                runtime.notice = None;
                runtime.notice_code = None;
                if unchanged && !generation_state(state).tablet_preferences_unsaved {
                    runtime.reply(state, service, Some(TabletConfigurationOutcome::Applied))
                } else {
                    update_generation_state(state, |generation| {
                        generation.tablet_preferences_unsaved = true
                    });
                    runtime.saving =
                        Some((service, persistent_state(state).tablet_devices.clone()));
                    if unchanged {
                        DesktopAction::SavePersistentState { request: None }
                    } else {
                        DesktopAction::None
                    }
                }
            }
        }
        Some(PendingTablet::Reconcile(targets)) => {
            let accepted =
                !failed && !obsolete && event.outcome == Some(TabletConfigurationOutcome::Applied);
            let mut unconfirmed = !accepted;
            for (device, key, settings) in targets {
                let confirmed = accepted
                    && runtime.inventory.devices.iter().any(|entry| {
                        entry.device == device
                            && tablet_key(entry).as_ref() == Some(&key)
                            && entry.problem.is_none()
                            && entry.configured == settings
                            && settings.resolve(&entry.defaults).ok().as_ref()
                                == Some(&entry.current)
                    });
                if confirmed {
                    runtime.restore_failures.remove(&key);
                } else {
                    runtime.restore_failures.insert(key);
                    unconfirmed = true;
                }
            }
            if unconfirmed {
                runtime.notice_code = Some("restore_failed");
                runtime.notice = Some(
                    event
                        .error
                        .unwrap_or_else(|| "Saved tablet settings could not be restored.".into()),
                );
            } else if runtime.restore_failures.is_empty()
                && runtime.notice_code == Some("restore_failed")
            {
                runtime.notice_code = None;
                runtime.notice = None;
            }
            DesktopAction::None
        }
        Some(PendingTablet::Restore) | None => {
            if !failed {
                runtime.reconcile = true;
            }
            DesktopAction::None
        }
    };
    desktop_actions([action, runtime.restore(state), runtime.answer_held(state)])
}

pub(super) fn handle_tablet_service_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<TabletRequest>(&body) else {
        return tablet_unavailable(
            request,
            "Settings sent an unsupported tablet request. Close and reopen Settings.",
        );
    };
    let (service, version) = match &call {
        TabletRequest::Query { service, version }
        | TabletRequest::Set {
            service, version, ..
        }
        | TabletRequest::Reset {
            service, version, ..
        } => (service, *version),
    };
    if descriptor || service != TABLET_SERVICE || version != TABLET_VERSION {
        return tablet_unavailable(request, "Settings and this desktop disagree about tablet settings. Restart SeedDesk and reopen Settings.");
    }
    TABLETS.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if runtime.pending.len() + runtime.held.len() >= 8 {
            return tablet_unavailable(
                request,
                "Another tablet request is in progress. Wait and refresh.",
            );
        }
        let (serial, device, settings) = match call {
            TabletRequest::Query { .. } => {
                if runtime.changing() {
                    runtime.held.push(request);
                    return DesktopAction::None;
                }
                let request = runtime.request(PendingTablet::Query(request));
                return DesktopAction::TabletInput {
                    input: TabletInputAction::Query { request },
                };
            }
            TabletRequest::Set {
                serial,
                device,
                settings,
                ..
            } => (serial, device, settings),
            TabletRequest::Reset { serial, device, .. } => {
                (serial, device, TabletSettings::default())
            }
        };
        if runtime.changing()
            || serial == 0
            || serial != runtime.inventory.serial
            || matches!(state.display_change, DisplayChange::Pending { .. })
        {
            return tablet_unavailable(
                request,
                "Device or display settings are changing. Refresh and try again.",
            );
        }
        let Some(target) = runtime
            .inventory
            .devices
            .iter()
            .find(|entry| entry.device == device)
        else {
            return tablet_unavailable(
                request,
                "The tablet disconnected. Refresh the device list.",
            );
        };
        if let Some(problem) = runtime.problem(target) {
            return tablet_unavailable(request, problem);
        }
        if let Err(error) = settings.resolve(&target.defaults) {
            return tablet_unavailable(request, error.to_string());
        }
        if !output_available(state, &settings) {
            return tablet_unavailable(
                request,
                "The selected display disconnected. Choose a connected display.",
            );
        }
        let key = tablet_key(target).expect("validated identity");
        let mut complete = owned_persistent_state(state);
        if settings == TabletSettings::default() {
            complete.tablet_devices.remove(&key);
        } else {
            complete
                .tablet_devices
                .insert(key.clone(), settings.clone());
        }
        if validate_tablet_preferences(&complete.tablet_devices).is_err()
            || serde_json::to_vec(&complete).map_or(true, |bytes| {
                bytes.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES - 1024
            })
        {
            return tablet_unavailable(
                request,
                "There is no room to save another tablet preference. Reset an unused tablet first.",
            );
        }
        let request = runtime.request(PendingTablet::Change {
            service: request,
            key,
            device,
            settings: settings.clone(),
        });
        DesktopAction::TabletInput {
            input: TabletInputAction::Configure {
                request,
                serial,
                configurations: vec![TabletDeviceConfiguration { device, settings }],
            },
        }
    })
}

pub(super) fn tablet_preferences_saved(
    state: &mut DesktopState,
    saved: &serde_json::Value,
    error: Option<String>,
) -> DesktopAction {
    TABLETS.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let saved = saved.get("tablet_devices").and_then(|value| {
            serde_json::from_value::<BTreeMap<String, TabletSettings>>(value.clone()).ok()
        });
        if saved.as_ref() != Some(&persistent_state(state).tablet_devices) {
            return DesktopAction::None;
        }
        update_generation_state(state, |generation| {
            generation.tablet_preferences_unsaved = error.is_some()
        });
        let Some((service, chosen)) = runtime.saving.take() else {
            return DesktopAction::None;
        };
        if saved.as_ref() != Some(&chosen) {
            runtime.saving = Some((service, chosen));
            return DesktopAction::None;
        }
        runtime.notice_code = error.as_ref().map(|_| "unsaved");
        runtime.notice = error.map(|_| {
            "Tablet settings took effect, but could not be saved. Retry to save them.".into()
        });
        desktop_actions([
            runtime.reply(state, service, Some(TabletConfigurationOutcome::Applied)),
            runtime.restore(state),
            runtime.answer_held(state),
        ])
    })
}

pub(super) fn tablet_service_closed(request: u64) {
    TABLETS.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.held.retain(|held| *held != request);
        // A sent hardware change still must settle and persist confirmed intent.
        // The relay safely ignores an answer for a departed caller.
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{PointerDeviceIdentity, TabletArea, TabletPressureCurve};
    fn state() -> DesktopState {
        TABLETS.with(|runtime| *runtime.borrow_mut() = TabletModel::default());
        super::super::tests::desk_state()
    }
    fn device(id: u64) -> TabletDevice {
        let defaults = TabletSettings {
            output: Some(TabletOutput::Automatic),
            active_area: Some(TabletArea::default()),
            preserve_aspect: Some(false),
            pressure_curve: Some(TabletPressureCurve::default()),
            buttons: Some(Vec::new()),
        };
        TabletDevice {
            device: id,
            name: "Fixture tablet ü".into(),
            identity: PointerDeviceIdentity {
                vendor: 1,
                product: 2,
                bus: "usb".into(),
                serial: "stable".into(),
                port: "socket".into(),
                interface: "pen".into(),
            },
            size_mm: Some(Point { x: 100.0, y: 60.0 }),
            current: defaults.clone(),
            defaults,
            configured: TabletSettings::default(),
            problem: None,
        }
    }
    fn event(
        request: Option<u64>,
        serial: u64,
        devices: Vec<TabletDevice>,
        outcome: Option<TabletConfigurationOutcome>,
    ) -> TabletDevicesEvent {
        TabletDevicesEvent {
            request,
            inventory: TabletDeviceInventory {
                serial,
                devices,
                tools: Vec::new(),
                truncated: false,
            },
            outcome,
            error: None,
        }
    }
    fn set(state: &mut DesktopState, settings: &TabletSettings) -> u64 {
        let action = handle_tablet_service_request(state, 99, serde_json::to_vec(&serde_json::json!({"service":"tablet_devices","version":1,"operation":"set","serial":1,"device":7,"settings":settings})).unwrap(), false);
        let DesktopAction::TabletInput {
            input: TabletInputAction::Configure { request, .. },
        } = action
        else {
            panic!("{action:?}");
        };
        request
    }
    #[test]
    fn tablet_query_inventory_and_pen_readings_save_no_preferences() {
        let mut state = state();
        receive_tablet_devices(&mut state, event(None, 1, vec![device(7)], None));
        let before = state.persistent_state.encode();
        let action = handle_tablet_service_request(
            &mut state,
            99,
            br#"{"operation":"query","service":"tablet_devices","version":1}"#.to_vec(),
            false,
        );
        let DesktopAction::TabletInput {
            input: TabletInputAction::Query { request },
        } = action
        else {
            panic!()
        };
        let reply =
            receive_tablet_devices(&mut state, event(Some(request), 1, vec![device(7)], None));
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } = reply else {
            panic!("{reply:?}");
        };
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["devices"][0]["name"], "Fixture tablet ü");
        assert_eq!(state.persistent_state, before);
        assert!(persistent_state(&state).tablet_devices.is_empty());
    }
    #[test]
    fn only_exact_confirmed_readback_overrides_are_saved_and_reset_removes_them() {
        let mut state = state();
        receive_tablet_devices(&mut state, event(None, 1, vec![device(7)], None));
        let settings = TabletSettings {
            preserve_aspect: Some(true),
            pressure_curve: Some(TabletPressureCurve { gamma: 0.8 }),
            ..TabletSettings::default()
        };
        let request = set(&mut state, &settings);
        assert!(persistent_state(&state).tablet_devices.is_empty());
        let mut confirmed = device(7);
        confirmed.current = settings.resolve(&confirmed.defaults).unwrap();
        confirmed.configured = settings.clone();
        receive_tablet_devices(
            &mut state,
            event(
                Some(request),
                2,
                vec![confirmed],
                Some(TabletConfigurationOutcome::Applied),
            ),
        );
        assert_eq!(
            persistent_state(&state).tablet_devices.values().next(),
            Some(&settings)
        );
        assert!(generation_state(&state).tablet_preferences_unsaved);
        let saved = state.persistent_state.encode();
        tablet_preferences_saved(&mut state, &saved, None);
        assert!(!generation_state(&state).tablet_preferences_unsaved);
        // Reset uses the current list and saves no effective-default readings.
        let action = handle_tablet_service_request(&mut state, 100, br#"{"operation":"reset","service":"tablet_devices","version":1,"serial":2,"device":7}"#.to_vec(), false);
        let DesktopAction::TabletInput {
            input:
                TabletInputAction::Configure {
                    request,
                    configurations,
                    ..
                },
        } = action
        else {
            panic!()
        };
        assert_eq!(configurations[0].settings, TabletSettings::default());
        receive_tablet_devices(
            &mut state,
            event(
                Some(request),
                3,
                vec![device(7)],
                Some(TabletConfigurationOutcome::Applied),
            ),
        );
        assert!(persistent_state(&state).tablet_devices.is_empty());
    }
    #[test]
    fn stale_removal_failure_and_readback_mismatch_never_save_the_candidate() {
        for outcome in [
            TabletConfigurationOutcome::Applied,
            TabletConfigurationOutcome::DeviceRemoved,
            TabletConfigurationOutcome::ApplyFailed,
            TabletConfigurationOutcome::RollbackFailed,
        ] {
            let mut state = state();
            receive_tablet_devices(&mut state, event(None, 1, vec![device(7)], None));
            let request = set(
                &mut state,
                &TabletSettings {
                    preserve_aspect: Some(true),
                    ..TabletSettings::default()
                },
            );
            receive_tablet_devices(
                &mut state,
                event(Some(request), 2, vec![device(7)], Some(outcome)),
            );
            assert!(persistent_state(&state).tablet_devices.is_empty());
        }
        let mut state = state();
        receive_tablet_devices(&mut state, event(None, 1, vec![device(7)], None));
        let settings = TabletSettings {
            preserve_aspect: Some(true),
            ..TabletSettings::default()
        };
        let request = set(&mut state, &settings);
        receive_tablet_devices(&mut state, event(None, 3, Vec::new(), None));
        let mut old = device(7);
        old.current = settings.resolve(&old.defaults).unwrap();
        old.configured = settings;
        receive_tablet_devices(
            &mut state,
            event(
                Some(request),
                2,
                vec![old],
                Some(TabletConfigurationOutcome::Applied),
            ),
        );
        assert!(persistent_state(&state).tablet_devices.is_empty());
    }
    #[test]
    fn saved_pressure_retries_once_when_tool_support_arrives_without_saving_readback() {
        let mut state = state();
        let supported = device(7);
        let key = tablet_key(&supported).unwrap();
        let saved = TabletSettings {
            pressure_curve: Some(TabletPressureCurve { gamma: 0.6 }),
            ..TabletSettings::default()
        };
        update_persistent_state(&mut state, |preferences| {
            preferences
                .tablet_devices
                .insert(key.clone(), saved.clone());
        });
        let before = state.persistent_state.encode();
        let mut connected = supported.clone();
        connected.defaults.pressure_curve = None;
        connected.current.pressure_curve = None;
        assert!(matches!(
            receive_tablet_devices(&mut state, event(None, 1, vec![connected], None)),
            DesktopAction::None
        ));
        assert_eq!(
            TABLETS.with(|runtime| runtime.borrow().notice_code),
            Some("restore_failed")
        );
        let action =
            receive_tablet_devices(&mut state, event(None, 2, vec![supported.clone()], None));
        let DesktopAction::TabletInput {
            input:
                TabletInputAction::Configure {
                    request,
                    configurations,
                    ..
                },
        } = action
        else {
            panic!("{action:?}")
        };
        assert_eq!(
            configurations,
            vec![TabletDeviceConfiguration {
                device: 7,
                settings: saved.clone()
            }]
        );
        assert!(matches!(
            receive_tablet_devices(&mut state, event(None, 3, vec![supported.clone()], None)),
            DesktopAction::None
        ));
        let mut confirmed = supported;
        confirmed.configured = saved.clone();
        confirmed.current = saved.resolve(&confirmed.defaults).unwrap();
        update_generation_state(&mut state, |generation| {
            generation.tablet_preferences_unsaved = true
        });
        assert!(matches!(
            receive_tablet_devices(
                &mut state,
                event(
                    Some(request),
                    4,
                    vec![confirmed.clone()],
                    Some(TabletConfigurationOutcome::Applied)
                )
            ),
            DesktopAction::None
        ));
        assert_eq!(TABLETS.with(|runtime| runtime.borrow().notice_code), None);
        assert!(matches!(
            receive_tablet_devices(&mut state, event(None, 5, vec![confirmed], None)),
            DesktopAction::None
        ));
        assert_eq!(state.persistent_state, before);
        assert!(generation_state(&state).tablet_preferences_unsaved);
    }

    #[test]
    fn correlated_refusal_finishes_without_saving_and_allows_a_new_request() {
        for outcome in [
            TabletConfigurationOutcome::InvalidConfiguration,
            TabletConfigurationOutcome::ApplyFailed,
        ] {
            let mut state = state();
            receive_tablet_devices(&mut state, event(None, 1, vec![device(7)], None));
            let settings = TabletSettings {
                preserve_aspect: Some(true),
                ..TabletSettings::default()
            };
            let request = set(&mut state, &settings);
            let mut refusal = event(Some(request), 1, vec![device(7)], Some(outcome));
            refusal.error = Some("External fixture refusal".into());
            let reply = receive_tablet_devices(&mut state, refusal);
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } = reply else {
                panic!("{reply:?}")
            };
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["outcome"],
                serde_json::to_value(outcome).unwrap()
            );
            assert!(persistent_state(&state).tablet_devices.is_empty());
            assert_ne!(set(&mut state, &settings), request);
        }
    }

    #[test]
    fn duplicates_remain_unsafe_after_one_disconnects_and_unsupported_refuses() {
        let mut duplicates = state();
        receive_tablet_devices(
            &mut duplicates,
            event(None, 1, vec![device(7), device(8)], None),
        );
        receive_tablet_devices(&mut duplicates, event(None, 2, vec![device(7)], None));
        let action = handle_tablet_service_request(&mut duplicates, 99, br#"{"operation":"reset","service":"tablet_devices","version":1,"serial":2,"device":7}"#.to_vec(), false);
        assert!(matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert!(persistent_state(&duplicates).tablet_devices.is_empty());
        let mut state = state();
        let mut unsupported = device(7);
        unsupported.defaults.pressure_curve = None;
        unsupported.current.pressure_curve = None;
        receive_tablet_devices(&mut state, event(None, 1, vec![unsupported], None));
        let body = serde_json::to_vec(&serde_json::json!({"operation":"set","service":"tablet_devices","version":1,"serial":1,"device":7,"settings":TabletSettings { pressure_curve: Some(TabletPressureCurve { gamma: 2.0 }), ..TabletSettings::default() }})).unwrap();
        assert!(matches!(
            handle_tablet_service_request(&mut state, 99, body, false),
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert!(persistent_state(&state).tablet_devices.is_empty());
    }
}
