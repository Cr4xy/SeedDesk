//! Tool connections and broker software settings, owned by the input thread.
use super::*;
use crate::desktop_protocol::*;
use smithay::backend::input::{
    TabletToolCapabilities as Caps, TabletToolDescriptor, TabletToolEvent, TabletToolType,
};
use smithay::reexports::input::event::tablet_tool::{TabletTool, TabletToolEventTrait};

#[derive(Default)]
pub(super) struct Tablets {
    inventory: TabletDeviceInventory,
    tools: HashMap<(u64, TabletTool), u64>,
    next: u64,
}

impl Tablets {
    pub(super) fn added<D: seat::SeatDevice>(&mut self, device: u64, native: &D) {
        if !native.has_capability(LibinputDeviceCapability::TabletTool) {
            return;
        }
        if self.inventory.devices.len() == MAX_TABLET_DEVICES {
            self.inventory.truncated = true;
            return;
        }
        let size_mm = native.size_mm();
        let defaults = TabletSettings {
            output: Some(TabletOutput::Automatic),
            active_area: Some(TabletArea::default()),
            preserve_aspect: size_mm.map(|_| false),
            pressure_curve: None,
            buttons: Some(Vec::new()),
        };
        self.inventory.devices.push(TabletDevice {
            device,
            name: devices::bounded(&native.name()),
            identity: devices::identity(native),
            size_mm,
            current: defaults.clone(),
            defaults,
            configured: TabletSettings::default(),
            problem: None,
        });
        self.changed();
    }

    pub(super) fn removed(&mut self, device: u64) -> bool {
        let before = self.inventory.devices.len();
        self.inventory
            .devices
            .retain(|entry| entry.device != device);
        self.inventory.tools.retain(|tool| tool.device != device);
        self.tools.retain(|(source, _), _| *source != device);
        let changed = self.inventory.devices.len() != before;
        if changed {
            self.changed();
        }
        changed
    }

    fn changed(&mut self) {
        self.inventory.serial = self
            .inventory
            .serial
            .checked_add(1)
            .expect("tablet inventory exhausted");
    }

    pub(super) fn report(
        &self,
        request: Option<u64>,
        outcome: Option<TabletConfigurationOutcome>,
        error: Option<String>,
    ) -> InputMessage {
        InputMessage::TabletDevices {
            event: TabletDevicesEvent {
                request,
                inventory: self.inventory.clone(),
                outcome,
                error,
            },
        }
    }

    pub(super) fn configure(
        &mut self,
        request: u64,
        serial: u64,
        configurations: &[TabletDeviceConfiguration],
    ) -> InputMessage {
        let unsupported = configurations.iter().any(|configuration| {
            self.inventory
                .devices
                .iter()
                .find(|device| device.device == configuration.device)
                .is_some_and(|device| {
                    configuration.settings.validate().is_ok()
                        && configuration.settings.resolve(&device.defaults).is_err()
                })
        });
        let missing = configurations.iter().any(|configuration| {
            !self
                .inventory
                .devices
                .iter()
                .any(|device| device.device == configuration.device)
        });
        let outcome = if serial != self.inventory.serial {
            Err((
                TabletConfigurationOutcome::StaleInventory,
                "The tablet list changed. Refresh it and try again.".to_owned(),
            ))
        } else if missing {
            Err((
                TabletConfigurationOutcome::DeviceRemoved,
                "The selected tablet was disconnected.".into(),
            ))
        } else if unsupported {
            Err((
                TabletConfigurationOutcome::UnsupportedSetting,
                "The tablet does not support a requested setting.".into(),
            ))
        } else {
            resolve_tablet_configurations(&self.inventory, serial, configurations).map_err(
                |error| {
                    (
                        TabletConfigurationOutcome::InvalidConfiguration,
                        error.to_string(),
                    )
                },
            )
        };
        match outcome {
            Err((outcome, error)) => self.report(Some(request), Some(outcome), Some(error)),
            Ok(resolved) => {
                // All these settings are broker transforms, not hardware setters.
                // Resolve the complete candidate before replacing any live entry;
                // the same retained values are the authoritative readback.
                for (configuration, resolved) in configurations.iter().zip(resolved) {
                    let device = self
                        .inventory
                        .devices
                        .iter_mut()
                        .find(|entry| entry.device == configuration.device)
                        .expect("validated connection");
                    device.current = resolved.settings;
                    device.configured = configuration.settings.clone();
                }
                self.changed();
                self.report(
                    Some(request),
                    Some(TabletConfigurationOutcome::Applied),
                    None,
                )
            }
        }
    }

    fn tool(
        &mut self,
        device: u64,
        native: TabletTool,
        descriptor: TabletToolDescriptor,
    ) -> Option<(u64, bool)> {
        if let Some(tool) = self.tools.get(&(device, native.clone())) {
            return Some((*tool, false));
        }
        let tool = self.register_tool(device, descriptor, native.is_unique())?;
        self.tools.insert((device, native), tool);
        Some((tool, true))
    }

    /// Allocate the device-scoped transport identity and capabilities once.
    /// Native and deterministic virtual seats share this inventory producer.
    pub(super) fn register_tool(
        &mut self,
        device: u64,
        descriptor: TabletToolDescriptor,
        unique: bool,
    ) -> Option<u64> {
        if self.inventory.tools.len() == MAX_TABLET_TOOLS {
            self.inventory.truncated = true;
            return None;
        }
        let entry = self
            .inventory
            .devices
            .iter_mut()
            .find(|entry| entry.device == device)?;
        let capabilities = DesktopTabletToolCapabilities {
            pressure: descriptor.capabilities.contains(Caps::PRESSURE),
            distance: descriptor.capabilities.contains(Caps::DISTANCE),
            tilt: descriptor.capabilities.contains(Caps::TILT),
            rotation: descriptor.capabilities.contains(Caps::ROTATION),
            slider: descriptor.capabilities.contains(Caps::SLIDER),
            wheel: descriptor.capabilities.contains(Caps::WHEEL),
        };
        if capabilities.pressure && entry.defaults.pressure_curve.is_none() {
            entry.defaults.pressure_curve = Some(TabletPressureCurve::default());
            entry.current.pressure_curve = entry.defaults.pressure_curve;
        }
        self.next = self
            .next
            .checked_add(1)
            .expect("tablet tool identity exhausted");
        let tool = self.next;
        let kind = match descriptor.tool_type {
            TabletToolType::Pen => DesktopTabletToolKind::Pen,
            TabletToolType::Eraser => DesktopTabletToolKind::Eraser,
            TabletToolType::Brush => DesktopTabletToolKind::Brush,
            TabletToolType::Pencil => DesktopTabletToolKind::Pencil,
            TabletToolType::Airbrush => DesktopTabletToolKind::Airbrush,
            TabletToolType::Mouse => DesktopTabletToolKind::Mouse,
            TabletToolType::Lens => DesktopTabletToolKind::Lens,
            TabletToolType::Totem => DesktopTabletToolKind::Totem,
            TabletToolType::Unknown => DesktopTabletToolKind::Unknown,
        };
        self.inventory.tools.push(DesktopTabletTool {
            device,
            tool,
            kind,
            hardware_serial: descriptor.hardware_serial,
            hardware_id: descriptor.hardware_id_wacom,
            unique,
            capabilities,
        });
        self.changed();
        Some(tool)
    }
}

impl State {
    pub(super) fn tablet_event<E>(&mut self, event: &E, change: Option<DesktopTabletChange>)
    where
        E: TabletToolEvent<LibinputInputBackend> + TabletToolEventTrait,
    {
        let native = event.device();
        let Some(device) = self.seat.configurations.connection(&native.id()) else {
            return;
        };
        let descriptor = TabletToolEvent::tool(event);
        let Some((tool, added)) = self.seat.tablets.tool(
            device,
            TabletToolEventTrait::tool(event),
            descriptor.clone(),
        ) else {
            return;
        };
        if added {
            self.send(self.seat.tablets.report(None, None, None));
        }
        self.activity.note(PhysicalActivityKind::Touch);
        let full = matches!(change, Some(DesktopTabletChange::ProximityIn { .. }));
        let caps = descriptor.capabilities;
        let axes = TabletToolAxes {
            position: (full || event.x_has_changed() || event.y_has_changed()).then(|| Point {
                x: AbsolutePositionEvent::x_transformed(event, 1),
                y: AbsolutePositionEvent::y_transformed(event, 1),
            }),
            delta: (event.x_has_changed() || event.y_has_changed()).then(|| Point {
                x: TabletToolEvent::delta_x(event),
                y: TabletToolEvent::delta_y(event),
            }),
            pressure: (caps.contains(Caps::PRESSURE)
                && (full || TabletToolEvent::pressure_has_changed(event)))
            .then(|| TabletToolEvent::pressure(event)),
            distance: (caps.contains(Caps::DISTANCE)
                && (full || TabletToolEvent::distance_has_changed(event)))
            .then(|| TabletToolEvent::distance(event)),
            tilt_x: (caps.contains(Caps::TILT)
                && (full || TabletToolEvent::tilt_x_has_changed(event)))
            .then(|| TabletToolEvent::tilt_x(event)),
            tilt_y: (caps.contains(Caps::TILT)
                && (full || TabletToolEvent::tilt_y_has_changed(event)))
            .then(|| TabletToolEvent::tilt_y(event)),
            rotation: (caps.contains(Caps::ROTATION)
                && (full || TabletToolEvent::rotation_has_changed(event)))
            .then(|| TabletToolEvent::rotation(event)),
            slider: (caps.contains(Caps::SLIDER)
                && (full || TabletToolEvent::slider_has_changed(event)))
            .then(|| TabletToolEvent::slider_position(event)),
            wheel: (caps.contains(Caps::WHEEL) && TabletToolEvent::wheel_has_changed(event)).then(
                || TabletToolWheel {
                    degrees: TabletToolEvent::wheel_delta(event),
                    clicks: TabletToolEvent::wheel_delta_discrete(event),
                },
            ),
        };
        let time = InputTime {
            epoch: self.source_epoch,
            micros: smithay::backend::input::Event::time(event),
        };
        // A tip touching down or a button pressed is a press, numbered as it
        // arrives like a mouse button or a key; only its own message carries
        // the number.
        let change = change.filter(|_| !full);
        let press_sequence = change
            .is_some_and(|change| {
                matches!(
                    change,
                    DesktopTabletChange::Tip { down: true }
                        | DesktopTabletChange::Button {
                            state: crate::desktop_protocol::DesktopPointerButtonState::Pressed,
                            ..
                        }
                )
            })
            .then(|| self.activity.number_press());
        let make = |change, press_sequence| InputMessage::TabletTool {
            input: DesktopTabletEvent {
                device,
                tool,
                time,
                change,
                press_sequence,
            },
            output: if matches!(change, DesktopTabletChange::ProximityIn { .. }) {
                native.output_name().map(|name| name.into_owned())
            } else {
                None
            },
        };
        let mut messages = Vec::with_capacity(3);
        if full {
            messages.push(make(DesktopTabletChange::ProximityIn { axes }, None));
        } else if axes != TabletToolAxes::default() {
            messages.push(make(DesktopTabletChange::Axes { axes }, None));
        }
        if let Some(change) = change {
            messages.push(make(change, press_sequence));
        }
        messages.push(make(DesktopTabletChange::Frame, None));
        let observed = self.input_source.event(
            self.source_epoch,
            &native.id(),
            Some(smithay::backend::input::Event::time(event)),
            ObservedInputKind::Touch,
        );
        if let Some(event) = observed {
            self.send(InputMessage::Observed { event, messages });
        } else {
            self.send_all(messages);
        }
    }
}

#[cfg(test)]
#[path = "tablet_tests.rs"]
mod tests;
