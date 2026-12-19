//! Standard tablet-v2 transport and one navigation path for unaware clients.
use super::*;
use crate::desktop_protocol::*;
use crate::model::Point;
use smithay::backend::input::{
    TabletToolCapabilities as Caps, TabletToolDescriptor, TabletToolType,
};
use smithay::wayland::tablet_manager::{
    TabletDescriptor, TabletHandle, TabletSeatTrait, TabletToolHandle,
};

smithay::delegate_tablet_manager!(WaylandState);

#[derive(Default)]
pub(super) struct Tablets {
    pub(super) inventory: TabletDeviceInventory,
    tools: BTreeMap<u64, Tool>,
    pointer_owner: Option<u64>,
}

struct Tool {
    descriptor: DesktopTabletTool,
    native: TabletToolHandle,
    tablet: TabletHandle,
    route: Option<Route>,
    normalized: Point,
    position: Point,
    tilt: (f64, f64),
    sample: TabletToolAxes,
    down: bool,
    time: InputTime,
    blocked: bool,
    area_cancelled: bool,
    buttons: BTreeMap<u32, u32>,
    output: Option<String>,
}

#[derive(Clone)]
enum Route {
    Shell(ShellInputTarget),
    Rich(WlSurface, SmithayPoint<f64, Logical>, f64),
    Pointer(WlSurface, SmithayPoint<f64, Logical>, f64),
}

fn same_route(left: &Option<Route>, right: &Option<Route>) -> bool {
    match (left, right) {
        (Some(Route::Shell(a)), Some(Route::Shell(b))) => a == b,
        (Some(Route::Rich(a, ..)), Some(Route::Rich(b, ..)))
        | (Some(Route::Pointer(a, ..)), Some(Route::Pointer(b, ..))) => a == b,
        (None, None) => true,
        _ => false,
    }
}

fn retain_axes(sample: &mut TabletToolAxes, changed: TabletToolAxes) {
    if changed.position.is_some() {
        sample.position = changed.position;
    }
    if changed.pressure.is_some() {
        sample.pressure = changed.pressure;
    }
    if changed.distance.is_some() {
        sample.distance = changed.distance;
    }
    if changed.tilt_x.is_some() {
        sample.tilt_x = changed.tilt_x;
    }
    if changed.tilt_y.is_some() {
        sample.tilt_y = changed.tilt_y;
    }
    if changed.rotation.is_some() {
        sample.rotation = changed.rotation;
    }
    if changed.slider.is_some() {
        sample.slider = changed.slider;
    }
}

fn descriptor(tool: &DesktopTabletTool) -> TabletToolDescriptor {
    let mut capabilities = Caps::empty();
    for (enabled, flag) in [
        (tool.capabilities.pressure, Caps::PRESSURE),
        (tool.capabilities.distance, Caps::DISTANCE),
        (tool.capabilities.tilt, Caps::TILT),
        (tool.capabilities.rotation, Caps::ROTATION),
        (tool.capabilities.slider, Caps::SLIDER),
        (tool.capabilities.wheel, Caps::WHEEL),
    ] {
        capabilities.set(flag, enabled);
    }
    let tool_type = match tool.kind {
        DesktopTabletToolKind::Pen => TabletToolType::Pen,
        DesktopTabletToolKind::Eraser => TabletToolType::Eraser,
        DesktopTabletToolKind::Brush => TabletToolType::Brush,
        DesktopTabletToolKind::Pencil => TabletToolType::Pencil,
        DesktopTabletToolKind::Airbrush => TabletToolType::Airbrush,
        DesktopTabletToolKind::Mouse => TabletToolType::Mouse,
        DesktopTabletToolKind::Lens => TabletToolType::Lens,
        DesktopTabletToolKind::Totem => TabletToolType::Totem,
        DesktopTabletToolKind::Unknown => TabletToolType::Unknown,
    };
    TabletToolDescriptor {
        tool_type,
        hardware_serial: tool.hardware_serial,
        hardware_id_wacom: tool.hardware_id,
        capabilities,
    }
}

impl Runtime {
    pub(super) fn handle_tablet_inventory(&mut self, event: TabletDevicesEvent) {
        if event.validate().is_err() {
            return;
        }
        let changed = self
            .tablets
            .inventory
            .devices
            .iter()
            .filter_map(|old| {
                event
                    .inventory
                    .devices
                    .iter()
                    .find(|new| old.device == new.device)
                    .filter(|new| old.current != new.current)
                    .map(|_| old.device)
            })
            .collect::<Vec<_>>();
        for device in changed {
            self.cancel_tablets(Some(device), InputCancelReason::TargetChanged);
        }
        let removed = self
            .tablets
            .tools
            .keys()
            .filter(|id| !event.inventory.tools.iter().any(|tool| tool.tool == **id))
            .copied()
            .collect::<Vec<_>>();
        let seat = self.wayland.seat.tablet_seat();
        for id in removed {
            if let Some(mut tool) = self.tablets.tools.remove(&id) {
                self.end_tablet_route(id, &mut tool, InputCancelReason::DeviceRemoved, 0);
            }
            seat.remove_tool_scoped(id);
            self.wayland.tablet_cursor_images.remove(&id);
        }
        for old in &self.tablets.inventory.devices {
            if !event
                .inventory
                .devices
                .iter()
                .any(|new| old.device == new.device)
            {
                seat.remove_tablet_scoped(old.device);
            }
        }
        for device in &event.inventory.devices {
            seat.add_tablet_scoped::<WaylandState>(
                &self.wayland.display_handle,
                device.device,
                &TabletDescriptor {
                    name: device.name.clone(),
                    usb_id: Some((device.identity.product, device.identity.vendor)),
                    syspath: None,
                },
            );
        }
        for tool in &event.inventory.tools {
            if self.tablets.tools.contains_key(&tool.tool) {
                continue;
            }
            let Some(tablet) = seat.get_tablet_scoped(tool.device) else {
                continue;
            };
            let display = self.wayland.display_handle.clone();
            let native =
                seat.add_tool_scoped(&mut self.wayland, &display, tool.tool, &descriptor(tool));
            self.tablets.tools.insert(
                tool.tool,
                Tool {
                    descriptor: tool.clone(),
                    native,
                    tablet,
                    route: None,
                    normalized: Point { x: 0.0, y: 0.0 },
                    position: Point { x: 0.0, y: 0.0 },
                    tilt: (0.0, 0.0),
                    sample: TabletToolAxes::default(),
                    down: false,
                    time: InputTime {
                        epoch: 1,
                        micros: 0,
                    },
                    blocked: false,
                    area_cancelled: false,
                    buttons: BTreeMap::new(),
                    output: None,
                },
            );
        }
        self.tablets.inventory = event.inventory.clone();
        self.dispatch_desktop_event(DesktopEvent::TabletDevices { event });
    }

    pub(super) fn configure_tablet_input(&mut self, input: TabletInputAction) -> Result<()> {
        // Malformed protocol work is distinct from a valid asynchronous request
        // whose hardware/output lifetime ended before the broker could apply it.
        input.validate()?;
        let request = match &input {
            TabletInputAction::Query { request } | TabletInputAction::Configure { request, .. } => {
                *request
            }
        };
        let missing_output = match &input {
            TabletInputAction::Configure { configurations, .. } => {
                configurations.iter().any(|configuration| {
                    matches!(&configuration.settings.output, Some(TabletOutput::Display { name })
                    if !self.wayland.desktop_displays.iter().any(|display| &display.name == name))
                })
            }
            TabletInputAction::Query { .. } => false,
        };
        let refusal = if missing_output {
            Some((
                TabletConfigurationOutcome::InvalidConfiguration,
                "The selected display is no longer connected.",
            ))
        } else if self.input.tablet_input(input).is_err() {
            Some((
                TabletConfigurationOutcome::ApplyFailed,
                "The input service is unavailable. Restart SeedDesk.",
            ))
        } else {
            None
        };
        if let Some((outcome, error)) = refusal {
            // Complete the same request without changing either software settings
            // or hardware. Generation can retire its pending request exactly once.
            self.dispatch_desktop_event(DesktopEvent::TabletDevices {
                event: TabletDevicesEvent {
                    request: Some(request),
                    inventory: self.tablets.inventory.clone(),
                    outcome: Some(outcome),
                    error: Some(error.into()),
                },
            });
        }
        Ok(())
    }

    fn tablet_position(
        &self,
        tool: &Tool,
        settings: &TabletSettings,
        stroke: bool,
    ) -> Option<Point> {
        let name = match &settings.output {
            Some(TabletOutput::Display { name }) => Some(name.as_str()),
            Some(TabletOutput::Desktop) => None,
            _ => tool.output.as_deref(),
        };
        let mut area = settings.active_area.unwrap_or_default();
        if settings.preserve_aspect == Some(true) {
            let device = self
                .tablets
                .inventory
                .devices
                .iter()
                .find(|device| device.device == tool.descriptor.device)?;
            let destination = if let Some(name) = name {
                let display = self
                    .wayland
                    .desktop_displays
                    .iter()
                    .find(|display| display.name == name)?;
                Point {
                    x: f64::from(display.mode.width),
                    y: f64::from(display.mode.height),
                }
            } else {
                let bounds = self.wayland.physical_pointer.bounds()?;
                Point {
                    x: f64::from(bounds.width),
                    y: f64::from(bounds.height),
                }
            };
            area = area.with_aspect(device.size_mm?, destination).ok()?;
        }
        let position = if stroke {
            area.normalize_stroke(tool.normalized).ok()??
        } else {
            area.normalize(tool.normalized).ok()?
        };
        if stroke {
            self.wayland
                .physical_pointer
                .direct_position(name, position)
        } else {
            self.wayland
                .physical_pointer
                .direct_pointer_position(name, position)
        }
    }

    fn tablet_route(&mut self, id: u64, tool: &Tool) -> Option<Route> {
        let position = tool.position;
        if let Some(target) = self.input_routing.shell.target_at(position) {
            return Some(Route::Shell(target));
        }
        if self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || self.wayland.desktop_claims_pointer_at(position)
        {
            return Some(Route::Shell(ShellInputTarget::Scene {
                epoch: self.input_routing.epoch,
            }));
        }
        let Some((surface, origin)) = self.wayland.touch_focus_at(position) else {
            return Some(Route::Shell(ShellInputTarget::Scene {
                epoch: self.input_routing.epoch,
            }));
        };
        let focus = self
            .wayland
            .seat_pointer_focus(position, (surface.clone(), origin));
        let origin = SmithayPoint::from(focus.origin);
        if tool.native.has_client(&surface) {
            Some(Route::Rich(surface, origin, focus.scale))
        } else if self.wayland.pressed_pointer_buttons.is_empty()
            && self.tablets.pointer_owner.is_none_or(|owner| owner == id)
        {
            self.tablets.pointer_owner = Some(id);
            Some(Route::Pointer(surface, origin, focus.scale))
        } else {
            None
        }
    }

    fn shell_tablet(&mut self, target: ShellInputTarget, input: DesktopTabletEvent) {
        self.dispatch_desktop_event(DesktopEvent::InputRouting {
            input: InputRoutingEvent::Tablet {
                target,
                input: Box::new(input),
            },
        });
    }

    fn pointer_tablet_motion(&mut self, tool: &Tool, time: u32, cancel: bool) {
        let Some(Route::Pointer(surface, origin, scale)) = &tool.route else {
            return;
        };
        let pointer = self.wayland.pointer.clone();
        let position = if cancel {
            Point {
                x: origin.x - 1.0,
                y: origin.y - 1.0,
            }
        } else {
            tool.position
        };
        pointer.motion(
            &mut self.wayland,
            Some((
                input_delivery::PointerFocusTarget::shown_at(surface.clone(), *scale),
                *origin,
            )),
            &SeatMotionEvent {
                location: (position.x, position.y).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
    }

    /// A real mouse resumes the one shared pointer route. End only the pen's
    /// compatibility grab before its buttons can capture mouse input elsewhere.
    pub(super) fn cancel_tablet_navigation(&mut self) {
        if let Some(id) = self.tablets.pointer_owner {
            if let Some(mut tool) = self.tablets.tools.remove(&id) {
                self.end_tablet_route(id, &mut tool, InputCancelReason::TargetChanged, 0);
                self.tablets.tools.insert(id, tool);
            }
        }
    }

    pub(super) fn tablet_pointer_holds(&self, button: u32) -> bool {
        self.tablets.tools.values().any(|tool| {
            matches!(tool.route, Some(Route::Pointer(..)))
                && (tool.buttons.values().any(|held| *held == button)
                    || (button == 272 && tool.down))
        })
    }

    fn pointer_tablet_button(&mut self, button: u32, pressed: bool, time: u32) -> bool {
        let pointer = self.wayland.pointer.clone();
        // A physical hold or another tool continues to own this logical button.
        if self.wayland.pressed_pointer_buttons.contains(&button)
            || self.tablets.tools.values().any(|tool| {
                matches!(tool.route, Some(Route::Pointer(..)))
                    && (tool.buttons.values().any(|held| *held == button)
                        || (button == 272 && tool.down))
            })
        {
            return false;
        }
        let serial = SERIAL_COUNTER.next_serial();
        if pressed {
            forget_seat_press(&self.wayland.seat, PressSource::Pointer);
        }
        pointer.button(
            &mut self.wayland,
            &SeatButtonEvent {
                button,
                state: if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
                serial,
                time,
            },
        );
        pointer.frame(&mut self.wayland);
        if pressed {
            if let Some(surface) = pointer.current_focus() {
                self.wayland
                    .remember_physical_user_intent(serial, surface.into(), None);
            }
        }
        true
    }

    fn end_tablet_route(&mut self, id: u64, tool: &mut Tool, reason: InputCancelReason, time: u32) {
        match tool.route.clone() {
            Some(Route::Shell(target)) => self.shell_tablet(
                target,
                DesktopTabletEvent {
                    device: tool.descriptor.device,
                    tool: id,
                    time: tool.time,
                    change: DesktopTabletChange::Cancel { reason },
                    press_sequence: None,
                },
            ),
            Some(Route::Rich(..)) => {
                for button in tool
                    .buttons
                    .values()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
                {
                    tool.native.button(
                        button,
                        ButtonState::Released,
                        SERIAL_COUNTER.next_serial(),
                        time,
                    );
                }
                tool.native.proximity_out(time);
            }
            Some(Route::Pointer(..)) => {
                self.pointer_tablet_motion(tool, time, true);
                let mut buttons = tool
                    .buttons
                    .values()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>();
                if tool.down {
                    buttons.insert(272);
                }
                for button in buttons {
                    self.pointer_tablet_button(button, false, time);
                }
                let pointer = self.wayland.pointer.clone();
                pointer.motion(
                    &mut self.wayland,
                    None,
                    &SeatMotionEvent {
                        location: (tool.position.x, tool.position.y).into(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                pointer.frame(&mut self.wayland);
            }
            None => {}
        }
        tool.route = None;
        tool.buttons.clear();
        tool.blocked = true;
        tool.area_cancelled = false;
        if self.tablets.pointer_owner == Some(id) {
            self.tablets.pointer_owner = None;
        }
        if self.wayland.tablet_cursor_tool == Some(id) {
            self.wayland.activate_tablet_cursor(None);
        }
    }

    pub(super) fn cancel_dead_tablet_targets(&mut self) {
        let ids = self
            .tablets
            .tools
            .iter()
            .filter_map(|(id, tool)| match &tool.route {
                Some(Route::Rich(surface, _, _) | Route::Pointer(surface, _, _))
                    if !surface.is_alive() =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for id in ids {
            let mut tool = self.tablets.tools.remove(&id).unwrap();
            self.end_tablet_route(id, &mut tool, InputCancelReason::TargetChanged, 0);
            self.tablets.tools.insert(id, tool);
        }
    }

    pub(super) fn cancel_withdrawn_tablets(&mut self, policy: &ShellInputPolicy) {
        let ids = self
            .tablets
            .tools
            .iter()
            .filter_map(|(id, tool)| match tool.route {
                Some(Route::Shell(target @ ShellInputTarget::Region { .. }))
                    if !policy.retains(target) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for id in ids {
            let mut tool = self.tablets.tools.remove(&id).unwrap();
            self.end_tablet_route(id, &mut tool, InputCancelReason::TargetChanged, 0);
            self.tablets.tools.insert(id, tool);
        }
    }

    pub(super) fn cancel_tablets(&mut self, device: Option<u64>, reason: InputCancelReason) {
        let ids = self
            .tablets
            .tools
            .iter()
            .filter_map(|(id, tool)| {
                device
                    .is_none_or(|device| tool.descriptor.device == device)
                    .then_some(*id)
            })
            .collect::<Vec<_>>();
        for id in ids {
            let mut tool = self.tablets.tools.remove(&id).unwrap();
            self.end_tablet_route(id, &mut tool, reason, 0);
            self.tablets.tools.insert(id, tool);
        }
    }

    pub(super) fn route_tablet(&mut self, mut input: DesktopTabletEvent, output: Option<String>) {
        let Some(mut tool) = self.tablets.tools.remove(&input.tool) else {
            return;
        };
        if input.device != tool.descriptor.device || input.validate_for(&tool.descriptor).is_err() {
            self.tablets.tools.insert(input.tool, tool);
            return;
        }
        tool.time = input.time;
        let time = (input.time.micros / 1000) as u32;
        let Some(settings) = self
            .tablets
            .inventory
            .devices
            .iter()
            .find(|device| device.device == input.device)
            .map(|device| device.current.clone())
        else {
            return;
        };
        if matches!(input.change, DesktopTabletChange::ProximityIn { .. }) {
            self.end_tablet_route(input.tool, &mut tool, InputCancelReason::LostContact, time);
            tool.blocked = false;
            tool.area_cancelled = false;
            tool.down = false;
            tool.output = output;
        }
        if matches!(input.change, DesktopTabletChange::Tip { down: false }) && tool.area_cancelled {
            tool.blocked = false;
            tool.area_cancelled = false;
            tool.down = false;
        }
        if tool.area_cancelled && !tool.down {
            if let DesktopTabletChange::Axes { axes } = input.change {
                if let Some(position) = axes.position {
                    tool.normalized = position;
                }
                if self.tablet_position(&tool, &settings, true).is_some() {
                    tool.blocked = false;
                    tool.area_cancelled = false;
                }
            }
        }
        if tool.blocked
            && !matches!(
                input.change,
                DesktopTabletChange::ProximityOut
                    | DesktopTabletChange::Cancel { .. }
                    | DesktopTabletChange::Removed
            )
        {
            if let DesktopTabletChange::Tip { down } = input.change {
                tool.down = down;
            }
            self.tablets.tools.insert(input.tool, tool);
            return;
        }
        let mut replace_change = None;
        let entering = matches!(input.change, DesktopTabletChange::ProximityIn { .. });
        if let DesktopTabletChange::Axes { axes } | DesktopTabletChange::ProximityIn { axes } =
            &mut input.change
        {
            if let Some(position) = axes.position {
                tool.normalized = position;
            }
            if let Some(pressure) = &mut axes.pressure {
                if let Some(curve) = settings.pressure_curve {
                    *pressure = curve.apply(*pressure).unwrap_or(*pressure);
                }
            }
            if let Some(tilt) = axes.tilt_x {
                tool.tilt.0 = tilt;
            }
            if let Some(tilt) = axes.tilt_y {
                tool.tilt.1 = tilt;
            }
            let mut route_entering = entering;
            // Hover follows protocol focus. A held tip/button captures the
            // target until release, even if another surface appears under it.
            if !tool.blocked
                && (tool.route.is_none()
                    || (!tool.down && tool.buttons.is_empty() && axes.position.is_some()))
            {
                if let Some(position) = self.tablet_position(&tool, &settings, false) {
                    tool.position = position;
                    let next = self.tablet_route(input.tool, &tool);
                    if !same_route(&tool.route, &next) {
                        if let Some(Route::Shell(target)) = tool.route.clone() {
                            tool.route = None;
                            self.shell_tablet(
                                target,
                                DesktopTabletEvent {
                                    device: input.device,
                                    tool: input.tool,
                                    time: input.time,
                                    change: DesktopTabletChange::ProximityOut,
                                    press_sequence: None,
                                },
                            );
                        } else {
                            self.end_tablet_route(
                                input.tool,
                                &mut tool,
                                InputCancelReason::TargetChanged,
                                time,
                            );
                        }
                        tool.blocked = false;
                        route_entering = true;
                    }
                    tool.route = next;
                    if matches!(tool.route, Some(Route::Pointer(..))) {
                        self.tablets.pointer_owner = Some(input.tool);
                    }
                    if tool.route.is_none() {
                        tool.blocked = true;
                    }
                }
            }
            let stroke = !matches!(tool.route, Some(Route::Pointer(..)));
            if let Some(position) = self.tablet_position(&tool, &settings, stroke) {
                tool.position = position;
                if axes.position.is_some() {
                    axes.position = Some(position);
                }
            } else {
                self.end_tablet_route(
                    input.tool,
                    &mut tool,
                    InputCancelReason::OutputChanged,
                    time,
                );
                tool.area_cancelled = true;
            }
            retain_axes(&mut tool.sample, *axes);
            if route_entering && !tool.blocked {
                let mut full = tool.sample;
                full.delta = axes.delta;
                full.wheel = axes.wheel;
                *axes = full;
                replace_change = Some(DesktopTabletChange::ProximityIn { axes: full });
            }
            let moved = (!tool.blocked)
                .then(|| {
                    self.model
                        .set_pointer_absolute(tool.position.x, tool.position.y)
                })
                .flatten();
            if let Some(moved) = moved {
                self.wayland.pointer_positions.deliver(moved.current);
                self.redraw_outputs(|output| {
                    output_shows_pointer_move(output, moved.previous, moved.current)
                });
            }
            if !tool.blocked {
                self.wayland.activate_tablet_cursor(
                    matches!(tool.route, Some(Route::Rich(..))).then_some(input.tool),
                );
            }
            match tool.route.clone() {
                Some(Route::Rich(surface, origin, scale)) => {
                    if let Some(value) = axes.pressure {
                        tool.native.pressure(value);
                    }
                    if let Some(value) = axes.distance {
                        tool.native.distance(value);
                    }
                    if axes.tilt_x.is_some() || axes.tilt_y.is_some() {
                        tool.native.tilt(tool.tilt);
                    }
                    if let Some(value) = axes.rotation {
                        tool.native.rotation(value);
                    }
                    if let Some(value) = axes.slider {
                        tool.native.slider_position(value);
                    }
                    if let Some(value) = axes.wheel {
                        tool.native.wheel(value.degrees, value.clicks);
                    }
                    if axes.position.is_some() || route_entering {
                        tool.native.motion(
                            (
                                origin.x + (tool.position.x - origin.x) / scale,
                                origin.y + (tool.position.y - origin.y) / scale,
                            )
                                .into(),
                            Some((surface, origin)),
                            &tool.tablet,
                            SERIAL_COUNTER.next_serial(),
                            time,
                        );
                    } else {
                        tool.native.frame(time);
                    }
                }
                Some(Route::Pointer(..)) => self.pointer_tablet_motion(&tool, time, false),
                _ => {}
            }
        }
        if let Some(change) = replace_change {
            input.change = change;
        }
        if matches!(
            input.change,
            DesktopTabletChange::Tip { down: true }
                | DesktopTabletChange::Button {
                    state: DesktopPointerButtonState::Pressed,
                    ..
                }
        ) {
            let surface = match &tool.route {
                Some(Route::Rich(surface, ..) | Route::Pointer(surface, ..)) => Some(surface),
                _ => None,
            };
            let window = surface.and_then(|surface| {
                self.wayland
                    .windows
                    .iter()
                    .find(|window| window.draws(surface))
                    .map(|window| window.id)
            });
            if window.is_some_and(|window| self.wayland.pause_window_control_at(window)) {
                self.end_tablet_route(
                    input.tool,
                    &mut tool,
                    InputCancelReason::TargetChanged,
                    time,
                );
                self.tablets.tools.insert(input.tool, tool);
                return;
            }
        }
        if !matches!(input.change, DesktopTabletChange::Button { .. }) {
            if let Some(Route::Shell(target)) = tool.route {
                self.shell_tablet(target, input);
            }
        }
        match input.change {
            DesktopTabletChange::Tip { down } if !tool.blocked => {
                if tool.down != down {
                    match tool.route {
                        Some(Route::Rich(ref surface, _, _)) => {
                            if down {
                                let serial = SERIAL_COUNTER.next_serial();
                                tool.native.tip_down(serial, time);
                                note_seat_press(
                                    &self.wayland.seat,
                                    PressSource::Tablet,
                                    serial,
                                    Some(surface),
                                );
                                self.wayland.remember_physical_user_intent(
                                    serial,
                                    surface.clone(),
                                    None,
                                );
                                self.note_client_contact(
                                    surface.clone(),
                                    DirectInputSource::Tablet {
                                        device: input.device,
                                        tool: input.tool,
                                    },
                                    input.time,
                                );
                            } else {
                                tool.native.tip_up(time);
                            }
                        }
                        Some(Route::Pointer(ref surface, ..)) => {
                            if !tool.buttons.values().any(|button| *button == 272) {
                                self.pointer_tablet_button(272, down, time);
                            } else if down {
                                // The tip is a real new gesture even when an aliased
                                // barrel button already holds logical primary.
                                self.wayland.remember_physical_user_intent(
                                    SERIAL_COUNTER.next_serial(),
                                    surface.clone(),
                                    None,
                                );
                            }
                            if down {
                                self.note_client_contact(
                                    surface.clone(),
                                    DirectInputSource::Tablet {
                                        device: input.device,
                                        tool: input.tool,
                                    },
                                    input.time,
                                );
                            }
                        }
                        _ => {}
                    }
                    tool.down = down;
                }
            }
            DesktopTabletChange::Button { button, state } if !tool.blocked => {
                let pressed = state == DesktopPointerButtonState::Pressed;
                let before = tool
                    .buttons
                    .values()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>();
                if pressed {
                    let mapped = settings
                        .buttons
                        .as_ref()
                        .and_then(|bindings| bindings.iter().find(|binding| binding.from == button))
                        .map_or(Some(button), |binding| binding.to);
                    if let Some(mapped) = mapped {
                        tool.buttons.entry(button).or_insert(mapped);
                    }
                } else {
                    tool.buttons.remove(&button);
                }
                let after = tool
                    .buttons
                    .values()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>();
                for button in before.symmetric_difference(&after).copied() {
                    let down = after.contains(&button);
                    match tool.route {
                        Some(Route::Rich(ref surface, ..)) => {
                            let serial = SERIAL_COUNTER.next_serial();
                            tool.native.button(
                                button,
                                if down {
                                    ButtonState::Pressed
                                } else {
                                    ButtonState::Released
                                },
                                serial,
                                time,
                            );
                            if down {
                                note_seat_press(
                                    &self.wayland.seat,
                                    PressSource::Tablet,
                                    serial,
                                    Some(surface),
                                );
                                self.wayland.remember_physical_user_intent(
                                    serial,
                                    surface.clone(),
                                    None,
                                );
                                self.note_client_contact(
                                    surface.clone(),
                                    DirectInputSource::Tablet {
                                        device: input.device,
                                        tool: input.tool,
                                    },
                                    input.time,
                                );
                            }
                        }
                        Some(Route::Pointer(ref surface, ..)) if button != 272 || !tool.down => {
                            if self.pointer_tablet_button(button, down, time) && down {
                                self.note_client_contact(
                                    surface.clone(),
                                    DirectInputSource::Tablet {
                                        device: input.device,
                                        tool: input.tool,
                                    },
                                    input.time,
                                );
                            }
                        }
                        Some(Route::Shell(target)) => self.shell_tablet(
                            target,
                            DesktopTabletEvent {
                                change: DesktopTabletChange::Button {
                                    button,
                                    state: if down {
                                        DesktopPointerButtonState::Pressed
                                    } else {
                                        DesktopPointerButtonState::Released
                                    },
                                },
                                ..input
                            },
                        ),
                        _ => {}
                    }
                }
            }
            DesktopTabletChange::ProximityOut => {
                if matches!(tool.route, Some(Route::Shell(..))) {
                    tool.route = None;
                }
                self.end_tablet_route(input.tool, &mut tool, InputCancelReason::LostContact, time);
            }
            DesktopTabletChange::Cancel { reason } => {
                self.end_tablet_route(input.tool, &mut tool, reason, time);
            }
            DesktopTabletChange::Removed => {
                self.end_tablet_route(
                    input.tool,
                    &mut tool,
                    InputCancelReason::DeviceRemoved,
                    time,
                );
            }
            DesktopTabletChange::Frame => {
                if matches!(tool.route, Some(Route::Pointer(..))) {
                    let pointer = self.wayland.pointer.clone();
                    pointer.frame(&mut self.wayland);
                }
            }
            _ => {}
        }
        self.tablets.tools.insert(input.tool, tool);
    }
}

impl WaylandState {
    pub(super) fn activate_tablet_cursor(&mut self, tool: Option<u64>) {
        if self.tablet_cursor_tool == tool {
            return;
        }
        self.tablet_cursor_tool = tool;
        let image = tool
            .and_then(|tool| self.tablet_cursor_images.get(&tool).cloned())
            .or_else(|| self.retained_input.current_cursor.clone())
            .unwrap_or(CursorImageStatus::Named(CursorIcon::Default));
        self.apply_client_cursor(image);
    }
}

impl TabletSeatHandler for WaylandState {
    fn tablet_tool_image_scoped(
        &mut self,
        identity: Option<u64>,
        _: &TabletToolDescriptor,
        image: CursorImageStatus,
    ) {
        if let Some(identity) = identity {
            self.tablet_cursor_images.insert(identity, image.clone());
            if self.tablet_cursor_tool == Some(identity) {
                self.apply_client_cursor(image);
            }
        }
    }
}
