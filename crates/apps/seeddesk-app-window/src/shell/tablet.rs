//! Tablet-v2 frames retain source axes and never also draw a pointer stroke.
use super::{Application, Shell, WindowId};
use seeddesk_app_ui::contact::ToolPointers;
use smithay_client_toolkit::reexports::client as wayland_client;
use smithay_client_toolkit::reexports::client::{
    globals::GlobalList, protocol::wl_seat::WlSeat, Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use smithay_client_toolkit::reexports::protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};
use std::collections::BTreeMap;

/// Client-local identity of one tool object, distinct even for serial-less pens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TabletToolId(pub u32);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabletToolType {
    #[default]
    Unknown,
    Pen,
    Eraser,
    Brush,
    Pencil,
    Airbrush,
    Finger,
    Mouse,
    Lens,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabletCapabilities {
    pub pressure: bool,
    pub distance: bool,
    pub tilt: bool,
    pub rotation: bool,
    pub slider: bool,
    pub wheel: bool,
}
/// Unsupported axes remain None. Pressure and distance are normalized to
/// 0..=1, slider to -1..=1, tilt/rotation and wheel to protocol degrees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabletAxes {
    pub position: bool,
    pub pressure: bool,
    pub distance: bool,
    pub tilt: bool,
    pub rotation: bool,
    pub slider: bool,
    pub wheel: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TabletToolSample {
    pub position: Option<(f64, f64)>,
    pub pressure: Option<f64>,
    pub distance: Option<f64>,
    pub tilt: Option<(f64, f64)>,
    pub rotation: Option<f64>,
    pub slider: Option<f64>,
    pub wheel: Option<(f64, i32)>,
    pub proximity: bool,
    pub down: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabletToolEventKind {
    ProximityIn {
        serial: u32,
    },
    Motion,
    Down {
        serial: u32,
    },
    Up,
    Button {
        serial: u32,
        button: u32,
        pressed: bool,
    },
    ProximityOut,
    Cancel,
    Removed,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabletToolEvent {
    pub tool: TabletToolId,
    pub tool_type: TabletToolType,
    pub capabilities: TabletCapabilities,
    pub hardware_serial: Option<u64>,
    pub hardware_id: Option<u64>,
    pub time: u32,
    pub changed: TabletAxes,
    pub kind: TabletToolEventKind,
    pub sample: TabletToolSample,
}

#[derive(Default)]
struct Tool {
    proxy: Option<ZwpTabletToolV2>,
    tablet: Option<u32>,
    window: Option<WindowId>,
    tool_type: TabletToolType,
    capabilities: TabletCapabilities,
    hardware_serial: Option<u64>,
    hardware_id: Option<u64>,
    sample: TabletToolSample,
    axes: TabletAxes,
    pending: Vec<TabletToolEventKind>,
    changed: bool,
}
impl Tool {
    fn event(&self, id: u32, time: u32, kind: TabletToolEventKind) -> TabletToolEvent {
        let mut sample = self.sample;
        match kind {
            TabletToolEventKind::Down { .. } => {
                sample.down = true;
                sample.proximity = true;
            }
            TabletToolEventKind::Up => sample.down = false,
            TabletToolEventKind::ProximityIn { .. } => sample.proximity = true,
            TabletToolEventKind::ProximityOut
            | TabletToolEventKind::Cancel
            | TabletToolEventKind::Removed => {
                sample.down = false;
                sample.proximity = false;
            }
            _ => {}
        }
        TabletToolEvent {
            tool: TabletToolId(id),
            time,
            kind,
            sample,
            changed: self.axes,
            tool_type: self.tool_type,
            capabilities: self.capabilities,
            hardware_serial: self.hardware_serial,
            hardware_id: self.hardware_id,
        }
    }
    fn edge(&mut self, kind: TabletToolEventKind) {
        if self.pending.len() < 64 {
            self.pending.push(kind);
        } else {
            self.pending.clear();
            self.pending.push(TabletToolEventKind::Cancel);
            self.sample.down = false;
            self.sample.proximity = false;
        }
    }
    fn frame(&mut self, id: u32, time: u32) -> Vec<TabletToolEvent> {
        let kinds = std::mem::take(&mut self.pending);
        let mut events: Vec<_> = kinds
            .into_iter()
            .map(|kind| self.event(id, time, kind))
            .collect();
        if self.changed
            && !events.iter().any(|event| {
                matches!(
                    event.kind,
                    TabletToolEventKind::Down { .. }
                        | TabletToolEventKind::Up
                        | TabletToolEventKind::ProximityOut
                        | TabletToolEventKind::Cancel
                        | TabletToolEventKind::Removed
                )
            })
        {
            events.push(self.event(id, time, TabletToolEventKind::Motion));
        }
        self.changed = false;
        self.axes = Default::default();
        self.sample.wheel = None;
        events
    }
}
#[derive(Default)]
pub(super) struct Tablets {
    manager: Option<ZwpTabletManagerV2>,
    seat: Option<ZwpTabletSeatV2>,
    devices: BTreeMap<u32, ZwpTabletV2>,
    tools: BTreeMap<u32, Tool>,
    pointers: ToolPointers<WindowId>,
    routes: BTreeMap<TabletToolId, (WindowId, bool)>,
    pub(super) rich: super::tablet_holds::Holds,
}
impl Tablets {
    pub(super) fn bind<A: Application>(
        &mut self,
        globals: &GlobalList,
        queue: &QueueHandle<Shell<A>>,
    ) {
        self.manager = globals.bind(queue, 1..=1, ()).ok();
    }
    pub(super) fn owns_pointer(&self) -> bool {
        self.pointers.owns_pointer() || self.rich.owns_pointer()
    }
}
impl<A: Application> Shell<A> {
    pub(super) fn tablet_seat_added(&mut self, seat: &WlSeat, queue: &QueueHandle<Self>) {
        let tablets = &mut self.desk.tablets;
        if tablets.seat.is_none() {
            if let Some(manager) = &tablets.manager {
                tablets.seat = Some(manager.get_tablet_seat(seat, queue, ()));
            }
        }
    }
    pub(super) fn tablet_arrived(&mut self, window: WindowId, event: TabletToolEvent) {
        if self.desk.state(window).is_none_or(|state| state.closing) {
            return;
        }
        if self.fence_admits(window, || super::fence::Held::Tablet(event)) {
            return;
        }
        self.tablet_in(window, event);
        self.note_field_wait(window, || super::fence::Held::Tablet(event));
    }

    pub(super) fn tablet_in(&mut self, window: WindowId, event: TabletToolEvent) {
        if self.desk.state(window).is_none() {
            return;
        }
        let owner = self.desk.tablets.routes.get(&event.tool).copied();
        if let Some((owner, _)) = owner {
            if owner != window {
                return;
            }
        }
        let id = event.tool.0 as i32;
        let rich_was_owned = self.desk.tablets.rich.owns(event.tool);
        let rich_occupied = !self.desk.pointer_buttons.is_empty()
            || self.desk.touches.owns_pointer()
            || self.desk.rich_touch_owner.is_some()
            || ((!self.desk.contact_buttons.is_empty() || self.desk.press_serial.is_some())
                && !self.desk.tablets.rich.owns(event.tool));
        if owner.is_some_and(|(_, claimed)| claimed) {
            self.desk
                .tablets
                .rich
                .update(event.tool, event.kind, rich_occupied);
            if !rich_was_owned && self.desk.tablets.rich.owns(event.tool) {
                self.suspend_mouse_hover();
            }
        }
        let serial = match event.kind {
            TabletToolEventKind::ProximityIn { serial }
            | TabletToolEventKind::Down { serial }
            | TabletToolEventKind::Button { serial, .. } => Some(serial),
            _ => None,
        };
        if let Some(serial) = serial {
            self.input_serial(
                serial,
                matches!(
                    event.kind,
                    TabletToolEventKind::Down { .. }
                        | TabletToolEventKind::Button { pressed: true, .. }
                ),
            );
        }
        let response = if matches!(event.kind, TabletToolEventKind::ProximityIn { .. })
            || owner.is_some_and(|(_, claimed)| claimed)
        {
            self.desk.forwarded_pointers.clear();
            self.desk.forwarding_window = Some(window);
            let response = self.app.tablet_tool(&mut self.desk, window, event);
            self.desk.forwarding_window = None;
            response
        } else {
            false
        };
        if matches!(event.kind, TabletToolEventKind::ProximityIn { .. }) {
            self.desk
                .tablets
                .routes
                .entry(event.tool)
                .or_insert((window, response));
        }
        let claimed = self
            .desk
            .tablets
            .routes
            .get(&event.tool)
            .is_none_or(|(_, claimed)| *claimed);
        let occupied = self.desk.touches.owns_pointer()
            || self.desk.rich_touch_owner.is_some()
            || self.desk.tablets.rich.owns_pointer()
            || !self.desk.pointer_buttons.is_empty()
            || ((!self.desk.contact_buttons.is_empty() || self.desk.press_serial.is_some())
                && !self.desk.tablets.pointers.owns(id));
        let actions = if !claimed {
            if let Some(position) = event.sample.position {
                self.desk.tablets.pointers.position(id, position);
            }
            match event.kind {
                TabletToolEventKind::ProximityIn { .. } => {
                    self.desk
                        .tablets
                        .pointers
                        .proximity(id, window, event.sample.position);
                    Vec::new()
                }
                TabletToolEventKind::Down { serial } => {
                    self.desk
                        .tablets
                        .pointers
                        .tip(id, true, Some(serial), event.time, occupied)
                }
                TabletToolEventKind::Up => self
                    .desk
                    .tablets
                    .pointers
                    .tip(id, false, None, event.time, occupied),
                TabletToolEventKind::Button {
                    serial,
                    button,
                    pressed,
                } => self
                    .desk
                    .tablets
                    .pointers
                    .button(id, button, pressed, serial, event.time, occupied),
                TabletToolEventKind::Motion => event
                    .sample
                    .position
                    .map(|at| self.desk.tablets.pointers.motion(id, at, event.time))
                    .unwrap_or_default(),
                TabletToolEventKind::Cancel
                | TabletToolEventKind::ProximityOut
                | TabletToolEventKind::Removed => self.desk.tablets.pointers.cancel_id(id),
            }
        } else {
            Vec::new()
        };
        if claimed && matches!(event.kind, TabletToolEventKind::ProximityIn { .. }) {
            self.desk
                .tablets
                .rich
                .update(event.tool, event.kind, rich_occupied);
        }
        if matches!(
            event.kind,
            TabletToolEventKind::Cancel
                | TabletToolEventKind::ProximityOut
                | TabletToolEventKind::Removed
        ) {
            self.desk.tablets.routes.remove(&event.tool);
        }
        self.contact_pointers(actions);
        let forwarded = std::mem::take(&mut self.desk.forwarded_pointers);
        if claimed {
            let owned = rich_was_owned || self.desk.tablets.rich.owns(event.tool);
            let hover = !self.desk.pointer_input_occupied()
                && !self.desk.tablets.rich.suppressed(event.tool);
            self.contact_pointers(
                forwarded
                    .into_iter()
                    .filter(|event| {
                        owned
                            || (hover
                                && matches!(
                                    event.kind,
                                    super::PointerEventKind::Enter { .. }
                                        | super::PointerEventKind::Motion { .. }
                                ))
                    })
                    .collect(),
            );
        }
    }

    pub(super) fn cancel_tablet_window(&mut self, window: WindowId) {
        let ids: Vec<_> = self
            .desk
            .tablets
            .routes
            .iter()
            .filter_map(|(id, (owner, _))| (*owner == window).then_some(*id))
            .collect();
        for id in ids {
            let event = if let Some(tool) = self.desk.tablets.tools.get_mut(&id.0) {
                tool.window = None;
                tool.pending.clear();
                tool.sample.proximity = false;
                tool.sample.down = false;
                tool.event(id.0, 0, TabletToolEventKind::Cancel)
            } else {
                Tool::default().event(id.0, 0, TabletToolEventKind::Cancel)
            };
            // Lifecycle cleanup must release the tool even after Closing,
            // or while raw input waits for a field's geometry.
            self.tablet_in(window, event);
        }
        // Test-injected tools have no native descriptor.
        let actions = self.desk.tablets.pointers.cancel_target(window);
        self.contact_pointers(actions);
    }

    pub(super) fn tablet_seat_removed(&mut self) {
        let windows: Vec<_> = self
            .desk
            .tablets
            .tools
            .values()
            .filter_map(|t| t.window)
            .collect();
        for window in windows {
            self.cancel_tablet_window(window);
        }
        let tablets = &mut self.desk.tablets;
        for (_, tool) in std::mem::take(&mut tablets.tools) {
            if let Some(proxy) = tool.proxy {
                proxy.destroy();
            }
        }
        for (_, tablet) in std::mem::take(&mut tablets.devices) {
            tablet.destroy();
        }
        if let Some(seat) = tablets.seat.take() {
            seat.destroy();
        }
    }
}
impl<A: Application> Dispatch<ZwpTabletManagerV2, ()> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpTabletManagerV2,
        _: <ZwpTabletManagerV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl<A: Application> Dispatch<ZwpTabletSeatV2, ()> for Shell<A> {
    fn event(
        state: &mut Self,
        _: &ZwpTabletSeatV2,
        event: zwp_tablet_seat_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                state.desk.tablets.devices.insert(id.id().protocol_id(), id);
            }
            zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                state.desk.tablets.tools.insert(
                    id.id().protocol_id(),
                    Tool {
                        proxy: Some(id),
                        ..Tool::default()
                    },
                );
            }
            zwp_tablet_seat_v2::Event::PadAdded { id } => id.destroy(),
            _ => {}
        }
    }
    wayland_client::event_created_child!(Shell<A>, ZwpTabletSeatV2, [0 => (ZwpTabletV2, ()), 1 => (ZwpTabletToolV2, ()), 2 => (ZwpTabletPadV2, ())]);
}
impl<A: Application> Dispatch<ZwpTabletV2, ()> for Shell<A> {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletV2,
        event: zwp_tablet_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zwp_tablet_v2::Event::Removed) {
            let id = proxy.id().protocol_id();
            let events: Vec<_> = state
                .desk
                .tablets
                .tools
                .iter_mut()
                .filter_map(|(tool_id, tool)| {
                    if tool.tablet != Some(id) {
                        return None;
                    }
                    let window = tool.window.take()?;
                    tool.pending.clear();
                    tool.sample.proximity = false;
                    tool.sample.down = false;
                    Some((window, tool.event(*tool_id, 0, TabletToolEventKind::Cancel)))
                })
                .collect();
            for (window, event) in events {
                state.tablet_arrived(window, event);
            }
            state.desk.tablets.devices.remove(&id);
            proxy.destroy();
        }
    }
}
impl<A: Application> Dispatch<ZwpTabletToolV2, ()> for Shell<A> {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletToolV2,
        event: zwp_tablet_tool_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        let entering = match &event {
            zwp_tablet_tool_v2::Event::ProximityIn { surface, .. } => state.desk.window_of(surface),
            _ => None,
        };
        let Some(tool) = state.desk.tablets.tools.get_mut(&id) else {
            return;
        };
        use zwp_tablet_tool_v2::{Capability as C, Event as E, Type as T};
        match event {
            E::Type { tool_type } => {
                tool.tool_type = match tool_type {
                    WEnum::Value(T::Pen) => TabletToolType::Pen,
                    WEnum::Value(T::Eraser) => TabletToolType::Eraser,
                    WEnum::Value(T::Brush) => TabletToolType::Brush,
                    WEnum::Value(T::Pencil) => TabletToolType::Pencil,
                    WEnum::Value(T::Airbrush) => TabletToolType::Airbrush,
                    WEnum::Value(T::Finger) => TabletToolType::Finger,
                    WEnum::Value(T::Mouse) => TabletToolType::Mouse,
                    WEnum::Value(T::Lens) => TabletToolType::Lens,
                    _ => TabletToolType::Unknown,
                }
            }
            E::HardwareSerial {
                hardware_serial_hi,
                hardware_serial_lo,
            } => {
                tool.hardware_serial =
                    Some((u64::from(hardware_serial_hi) << 32) | u64::from(hardware_serial_lo))
            }
            E::HardwareIdWacom {
                hardware_id_hi,
                hardware_id_lo,
            } => {
                tool.hardware_id =
                    Some((u64::from(hardware_id_hi) << 32) | u64::from(hardware_id_lo))
            }
            E::Capability {
                capability: WEnum::Value(capability),
            } => match capability {
                C::Pressure => tool.capabilities.pressure = true,
                C::Distance => tool.capabilities.distance = true,
                C::Tilt => tool.capabilities.tilt = true,
                C::Rotation => tool.capabilities.rotation = true,
                C::Slider => tool.capabilities.slider = true,
                C::Wheel => tool.capabilities.wheel = true,
                _ => {}
            },
            E::ProximityIn { serial, tablet, .. } => {
                tool.window = entering;
                tool.tablet = Some(tablet.id().protocol_id());
                tool.sample = TabletToolSample {
                    proximity: true,
                    ..Default::default()
                };
                tool.edge(TabletToolEventKind::ProximityIn { serial });
            }
            E::ProximityOut => {
                tool.sample.proximity = false;
                tool.sample.down = false;
                tool.edge(TabletToolEventKind::ProximityOut);
            }
            E::Down { serial } => {
                tool.sample.down = true;
                tool.edge(TabletToolEventKind::Down { serial });
            }
            E::Up => {
                tool.sample.down = false;
                tool.edge(TabletToolEventKind::Up);
            }
            E::Motion { x, y } if x.is_finite() && y.is_finite() => {
                tool.sample.position = Some((x, y));
                tool.changed = true;
                tool.axes.position = true;
            }
            E::Pressure { pressure } => {
                tool.sample.pressure = Some(f64::from(pressure.min(65535)) / 65535.0);
                tool.changed = true;
                tool.axes.pressure = true;
            }
            E::Distance { distance } => {
                tool.sample.distance = Some(f64::from(distance.min(65535)) / 65535.0);
                tool.changed = true;
                tool.axes.distance = true;
            }
            E::Tilt { tilt_x, tilt_y } if tilt_x.is_finite() && tilt_y.is_finite() => {
                tool.sample.tilt = Some((tilt_x.clamp(-90., 90.), tilt_y.clamp(-90., 90.)));
                tool.changed = true;
                tool.axes.tilt = true;
            }
            E::Rotation { degrees } if degrees.is_finite() => {
                tool.sample.rotation = Some(degrees.rem_euclid(360.));
                tool.changed = true;
                tool.axes.rotation = true;
            }
            E::Slider { position } => {
                tool.sample.slider = Some(f64::from(position.clamp(-65535, 65535)) / 65535.);
                tool.changed = true;
                tool.axes.slider = true;
            }
            E::Wheel { degrees, clicks } if degrees.is_finite() => {
                tool.sample.wheel = Some((degrees, clicks));
                tool.changed = true;
                tool.axes.wheel = true;
            }
            E::Button {
                serial,
                button,
                state: WEnum::Value(button_state),
            } => {
                tool.edge(TabletToolEventKind::Button {
                    serial,
                    button,
                    pressed: button_state == zwp_tablet_tool_v2::ButtonState::Pressed,
                });
            }
            E::Frame { time } => {
                let window = tool.window;
                let events = tool.frame(id, time);
                if !tool.sample.proximity {
                    tool.window = None;
                }
                if let Some(window) = window {
                    for event in events {
                        state.tablet_arrived(window, event);
                    }
                }
            }
            E::Removed => {
                let window = tool.window;
                let event = tool.event(id, 0, TabletToolEventKind::Removed);
                state.desk.tablets.tools.remove(&id);
                if let Some(window) = window {
                    state.tablet_arrived(window, event);
                }
                proxy.destroy();
            }
            _ => {}
        }
    }
}
// Pads are not pen tools. Dispose their child objects without interpreting
// pad buttons as pen strokes; queued announcements can still arrive after destroy.
impl<A: Application> Dispatch<ZwpTabletPadV2, ()> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpTabletPadV2,
        event: zwp_tablet_pad_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_tablet_pad_v2::Event::Group { pad_group } = event {
            pad_group.destroy();
        }
    }
    wayland_client::event_created_child!(Shell<A>, ZwpTabletPadV2, [0 => (ZwpTabletPadGroupV2, ())]);
}
impl<A: Application> Dispatch<ZwpTabletPadGroupV2, ()> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpTabletPadGroupV2,
        event: zwp_tablet_pad_group_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_pad_group_v2::Event::Ring { ring } => ring.destroy(),
            zwp_tablet_pad_group_v2::Event::Strip { strip } => strip.destroy(),
            _ => {}
        }
    }
    wayland_client::event_created_child!(Shell<A>, ZwpTabletPadGroupV2, [1 => (ZwpTabletPadRingV2, ()), 2 => (ZwpTabletPadStripV2, ())]);
}
macro_rules! ignored { ($($ty:ty),*) => { $(impl<A: Application> Dispatch<$ty, ()> for Shell<A> { fn event(_: &mut Self, _: &$ty, _: <$ty as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} })* }; }
ignored!(ZwpTabletPadRingV2, ZwpTabletPadStripV2);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_frame_uses_final_axes_with_ordered_edges_and_no_extra_motion() {
        let mut tool = Tool {
            tool_type: TabletToolType::Eraser,
            capabilities: TabletCapabilities {
                pressure: true,
                tilt: true,
                ..Default::default()
            },
            ..Default::default()
        };
        tool.edge(TabletToolEventKind::ProximityIn { serial: 1 });
        tool.edge(TabletToolEventKind::Down { serial: 2 });
        tool.sample.position = Some((10., 20.));
        tool.sample.pressure = Some(0.25);
        tool.sample.tilt = Some((12., -5.));
        tool.sample.proximity = true;
        tool.sample.down = true;
        tool.changed = true;
        tool.axes.tilt = true;
        tool.axes.pressure = true;
        tool.axes.position = true;
        tool.edge(TabletToolEventKind::Button {
            serial: 3,
            button: 331,
            pressed: true,
        });
        let events = tool.frame(9, 100);
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].sample.pressure, Some(0.25));
        assert_eq!(events[1].sample.tilt, Some((12., -5.)));
        assert_eq!(events[1].tool_type, TabletToolType::Eraser);
        assert!(matches!(
            events[2].kind,
            TabletToolEventKind::Button { pressed: true, .. }
        ));
        tool.edge(TabletToolEventKind::Up);
        tool.edge(TabletToolEventKind::ProximityOut);
        let events = tool.frame(9, 101);
        assert!(!events[0].sample.down);
        assert!(!events[1].sample.proximity);
        assert!(tool.frame(9, 102).is_empty());
    }
}
