//! Observe the actual standard tablet protocol, including its frame order.
use super::*;
use smithay::reexports::wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TabletProbeChange {
    Added,
    Removed,
    Type(u32),
    Serial(u64),
    Hardware(u64),
    Capability(u32),
    Done,
    ProximityIn {
        serial: u32,
        surface: u32,
    },
    ProximityOut,
    Down(u32),
    Up,
    Position(f64, f64),
    Pressure(u32),
    Distance(u32),
    Tilt(f64, f64),
    Rotation(f64),
    Slider(i32),
    Wheel(f64, i32),
    Button {
        serial: u32,
        button: u32,
        pressed: bool,
    },
    Frame(u32),
    TabletAdded(u32),
    TabletId(u32, u32),
    TabletRemoved(u32),
}

#[derive(Default)]
pub(crate) struct TabletProbe {
    pub(crate) events: Vec<(u32, TabletProbeChange)>,
    tools: BTreeMap<u32, ZwpTabletToolV2>,
    tablets: BTreeMap<u32, ZwpTabletV2>,
    seat: Option<ZwpTabletSeatV2>,
}

impl Probe {
    pub(in crate::compositor::headless) fn bind_tablets(&mut self, session: &mut HeadlessSession) {
        let (name, _) = self.state.globals["zwp_tablet_manager_v2"];
        let handle = self.handle();
        let manager: ZwpTabletManagerV2 = self.registry.bind(name, 1, &handle, ());
        self.state.tablet_probe.seat = Some(manager.get_tablet_seat(&self.seat, &handle, ()));
        manager.destroy();
        session.roundtrip(self);
    }
    pub(in crate::compositor::headless) fn tablet_cursor_shape(
        &mut self,
        session: &mut HeadlessSession,
        tool: u32,
        serial: u32,
        shape: ProbeCursorShape,
    ) {
        let cursor = self.cursor_shapes.get_tablet_tool_v2(
            &self.state.tablet_probe.tools[&tool],
            &self.handle(),
            (),
        );
        cursor.set_shape(serial, shape);
        session.roundtrip(self);
        cursor.destroy();
    }
    pub(in crate::compositor::headless) fn tablet_cursor(
        &mut self,
        session: &mut HeadlessSession,
        tool: u32,
        serial: u32,
    ) {
        self.state.tablet_probe.tools[&tool].set_cursor(serial, None, 0, 0);
        session.roundtrip(self);
    }
}

::wayland_client::delegate_noop!(ProbeState: ignore ZwpTabletManagerV2);
impl Dispatch<ZwpTabletSeatV2, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ZwpTabletSeatV2,
        event: zwp_tablet_seat_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                let object = id.id().protocol_id();
                state
                    .tablet_probe
                    .events
                    .push((object, TabletProbeChange::Added));
                state.tablet_probe.tools.insert(object, id);
            }
            zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                let object = id.id().protocol_id();
                state
                    .tablet_probe
                    .events
                    .push((object, TabletProbeChange::TabletAdded(object)));
                state.tablet_probe.tablets.insert(object, id);
            }
            _ => {}
        }
    }
    ::wayland_client::event_created_child!(Self,ZwpTabletSeatV2,[0=>(ZwpTabletV2,()),1=>(ZwpTabletToolV2,())]);
}
probe_dispatch!(ZwpTabletV2, () => |state, tablet, event, _| {
    let id = tablet.id().protocol_id();
    match event {
        zwp_tablet_v2::Event::Id { vid, pid } => {
            state
                .tablet_probe
                .events
                .push((id, TabletProbeChange::TabletId(vid, pid)));
        }
        zwp_tablet_v2::Event::Removed => {
            state
                .tablet_probe
                .events
                .push((id, TabletProbeChange::TabletRemoved(id)));
            tablet.destroy();
        }
        _ => {}
    }
});
probe_dispatch!(ZwpTabletToolV2, () => |state, tool, event, _| {
    use zwp_tablet_tool_v2::Event as E;
    let change = match event {
        E::Type { tool_type } => TabletProbeChange::Type(tool_type.into()),
        E::HardwareSerial {
            hardware_serial_hi,
            hardware_serial_lo,
        } => TabletProbeChange::Serial(
            (u64::from(hardware_serial_hi) << 32) | u64::from(hardware_serial_lo),
        ),
        E::HardwareIdWacom {
            hardware_id_hi,
            hardware_id_lo,
        } => TabletProbeChange::Hardware(
            (u64::from(hardware_id_hi) << 32) | u64::from(hardware_id_lo),
        ),
        E::Capability { capability } => TabletProbeChange::Capability(capability.into()),
        E::Done => TabletProbeChange::Done,
        E::Removed => {
            tool.destroy();
            TabletProbeChange::Removed
        }
        E::ProximityIn {
            serial, surface, ..
        } => TabletProbeChange::ProximityIn {
            serial,
            surface: surface.id().protocol_id(),
        },
        E::ProximityOut => TabletProbeChange::ProximityOut,
        E::Down { serial } => TabletProbeChange::Down(serial),
        E::Up => TabletProbeChange::Up,
        E::Motion { x, y } => TabletProbeChange::Position(x, y),
        E::Pressure { pressure } => TabletProbeChange::Pressure(pressure),
        E::Distance { distance } => TabletProbeChange::Distance(distance),
        E::Tilt { tilt_x, tilt_y } => TabletProbeChange::Tilt(tilt_x, tilt_y),
        E::Rotation { degrees } => TabletProbeChange::Rotation(degrees),
        E::Slider { position } => TabletProbeChange::Slider(position),
        E::Wheel { degrees, clicks } => TabletProbeChange::Wheel(degrees, clicks),
        E::Button {
            serial,
            button,
            state,
        } => TabletProbeChange::Button {
            serial,
            button,
            pressed: state == WEnum::Value(zwp_tablet_tool_v2::ButtonState::Pressed),
        },
        E::Frame { time } => TabletProbeChange::Frame(time),
        _ => return,
    };
    state
        .tablet_probe
        .events
        .push((tool.id().protocol_id(), change));
});
