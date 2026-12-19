//! SeedDesk patch: a client holding thousands of objects in a seat's or an
//! output's shared lists, or thousands of subsurfaces under one parent, is
//! torn down by keyed removals.
//!
//! On disconnect every object of the client is destroyed in one dispatch.
//! Each test floods lists from one client, destroys some objects explicitly,
//! connects a second client, disconnects the first and checks that only the
//! second client's entries remain and still receive their events. The test
//! counters of [`ObjectMap`](crate::utils::object_map::ObjectMap) and of the
//! subsurface child list show the cost deterministically: the teardown
//! performs a keyed removal per object and visits a bounded number of passes
//! over the lists, where the former per-object scans visited about N²/2
//! entries, millions for these sizes.

use std::cell::{Cell, RefCell};

use wayland_protocols::{
    ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1,
    wp::{
        primary_selection::zv1::server::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
        pointer_gestures::zv1::server::zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        relative_pointer::zv1::server::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2,
        text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    },
    xdg::xdg_output::zv1::server::zxdg_output_manager_v1::ZxdgOutputManagerV1,
};
use wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_server::{
    protocol::{
        wl_data_device_manager::WlDataDeviceManager, wl_output::WlOutput, wl_seat::WlSeat,
        wl_subcompositor::WlSubcompositor, wl_surface::WlSurface,
    },
    Resource,
};

use super::{
    compositor::get_children,
    output::OutputManagerState,
    pointer_gestures::PointerGesturesState,
    relative_pointer::RelativePointerManagerState,
    selection::{
        data_device::{set_data_device_focus, set_data_device_selection, DataDeviceState},
        ext_data_control, primary_selection, refresh_data_control_clipboard, seat_data::SeatData,
        wlr_data_control,
    },
    tablet_manager::{TabletDescriptor, TabletManagerState, TabletSeatTrait},
    test_support::{Event, Fixture, State},
    text_input::{TextInputHandle, TextInputManagerState},
};
use crate::{
    backend::input::{TabletToolCapabilities, TabletToolDescriptor, TabletToolType},
    input::{
        keyboard::XkbConfig,
        pointer::{GestureSwipeBeginEvent, MotionEvent, RelativeMotionEvent},
        touch::DownEvent,
        SeatHandler,
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    utils::{object_map::test_counters, Serial},
};

/// Objects the flooding client creates in one list: thousands, enough that
/// a scan per destroyed object would visit millions of entries.
const MANY: usize = 3000;
/// Of those, the objects the client destroys itself before disconnecting.
const DESTROYED: usize = 500;

/// Create `count` objects with `create`, reading the replies after each so
/// that the server's outgoing buffer never fills.
fn create_many(f: &mut Fixture, count: usize, mut create: impl FnMut(&mut Fixture) -> u32) -> Vec<u32> {
    (0..count)
        .map(|_| {
            let id = create(f);
            f.events();
            id
        })
        .collect()
}

/// Send the request `opcode`, which takes no arguments, to each of `ids`,
/// returning the entries visited meanwhile.
fn send_counted(f: &mut Fixture, ids: &[u32], opcode: u16) -> usize {
    test_counters::reset();
    for &id in ids {
        f.request(id, opcode, &[]);
    }
    test_counters::read().1
}

/// Disconnect the active client, returning the keyed removals and visited
/// entries of its teardown.
fn disconnect_counted(f: &mut Fixture) -> (usize, usize) {
    test_counters::reset();
    f.disconnect();
    test_counters::read()
}

/// Assert the teardown of `remaining` entries removed each by id and did not
/// scan the shared lists per object. Dropping emptied slots visits at most
/// about four entries per removed object over the whole teardown, plus the
/// handful of entries the second client keeps.
fn assert_keyed_teardown((removals, visits): (usize, usize), remaining: usize) {
    assert!(
        removals >= remaining,
        "{removals} keyed removals for {remaining} objects"
    );
    assert!(
        visits <= 4 * remaining + 32,
        "teardown of {remaining} objects visited {visits} list entries"
    );
}

/// The id a `new_id` event argument names, the first word of its payload.
fn new_id(event: &Event) -> u32 {
    u32::from_ne_bytes(event.payload[..4].try_into().unwrap())
}

fn opcodes(events: &[Event], object: u32) -> Vec<u16> {
    events
        .iter()
        .filter(|event| event.object == object)
        .map(|event| event.opcode)
        .collect()
}

#[test]
fn disconnecting_a_client_with_thousands_of_pointers_and_keyboards_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let mut seat = f.state.seat_state().new_wl_seat(&dh, "test");
    let pointer = seat.add_pointer();
    let keyboard = seat.add_keyboard(XkbConfig::default(), 200, 25).unwrap();

    let flood_seat = f.bind_global::<WlSeat>(5).id().protocol_id();
    let pointers = create_many(&mut f, MANY, |f| {
        let id = f.new_id();
        f.request(flood_seat, 0, &[id]);
        id
    });
    let keyboards = create_many(&mut f, MANY, |f| {
        let id = f.new_id();
        f.request(flood_seat, 1, &[id]);
        id
    });
    // wl_pointer.release and wl_keyboard.release.
    assert_eq!(send_counted(&mut f, &pointers[..DESTROYED], 1), 0);
    assert_eq!(send_counted(&mut f, &keyboards[..DESTROYED], 0), 0);
    let remaining = 2 * (MANY - DESTROYED);
    let known_pointers = || pointer.wl_pointer.known_pointers.lock().unwrap().len();
    let known_keyboards = || keyboard.arc.known_kbds.lock().unwrap().len();
    assert_eq!((known_pointers(), known_keyboards()), (MANY - DESTROYED, MANY - DESTROYED));

    let mut aside = f.connect();
    let surface = f.surface();
    let other_seat = f.bind_global::<WlSeat>(5).id().protocol_id();
    let other_pointer = f.new_id();
    f.request(other_seat, 0, &[other_pointer]);
    let other_keyboard = f.new_id();
    f.request(other_seat, 1, &[other_keyboard]);
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), remaining);
    f.swap_connection(&mut aside);
    assert_eq!((known_pointers(), known_keyboards()), (1, 1));

    pointer.motion(
        &mut f.state,
        Some((surface.clone(), (0.0, 0.0).into())),
        &MotionEvent {
            location: (5.0, 5.0).into(),
            serial: Serial::from(7),
            time: 1,
        },
    );
    keyboard.set_focus(&mut f.state, Some(surface), Serial::from(8));
    let events = f.events();
    // wl_pointer.enter and wl_keyboard.enter.
    assert!(opcodes(&events, other_pointer).contains(&0));
    assert!(opcodes(&events, other_keyboard).contains(&1));
}

#[test]
fn disconnecting_a_client_with_thousands_of_outputs_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let output = Output::new(
        "test".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "test".into(),
            model: "test".into(),
        },
    );
    let mode = Mode {
        size: (800, 600).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output.create_global::<State>(&dh);
    OutputManagerState::new_with_xdg_output::<State>(&dh);

    let manager = f.bind_global::<ZxdgOutputManagerV1>(3).id().protocol_id();
    let mut wl_outputs = Vec::new();
    let xdg_outputs = create_many(&mut f, MANY, |f| {
        let wl_output = f.bind_global::<WlOutput>(4).id().protocol_id();
        wl_outputs.push(wl_output);
        let id = f.new_id();
        f.request(manager, 1, &[id, wl_output]);
        id
    });
    // zxdg_output_v1.destroy and wl_output.release.
    assert_eq!(send_counted(&mut f, &xdg_outputs[..DESTROYED], 0), 0);
    assert_eq!(send_counted(&mut f, &wl_outputs[..DESTROYED], 0), 0);
    let remaining = 2 * (MANY - DESTROYED);
    let xdg_output = output.inner.0.lock().unwrap().xdg_output.clone().unwrap();
    let known = || {
        (
            output.inner.0.lock().unwrap().instances.len(),
            xdg_output.inner.lock().unwrap().instances.len(),
        )
    };
    assert_eq!(known(), (MANY - DESTROYED, MANY - DESTROYED));

    let mut aside = f.connect();
    let other_manager = f.bind_global::<ZxdgOutputManagerV1>(3).id().protocol_id();
    let other_output = f.bind_global::<WlOutput>(4);
    let other_xdg_output = f.new_id();
    f.request(
        other_manager,
        1,
        &[other_xdg_output, other_output.id().protocol_id()],
    );
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), remaining);
    f.swap_connection(&mut aside);
    assert_eq!(known(), (1, 1));
    assert!(output.owns(&other_output));

    output.change_current_state(
        Some(Mode {
            size: (1024, 768).into(),
            refresh: 60_000,
        }),
        None,
        None,
        None,
    );
    let events = f.events();
    // wl_output.mode then done; zxdg_output_v1.logical_size.
    assert_eq!(opcodes(&events, other_output.id().protocol_id()), vec![1, 2]);
    assert!(opcodes(&events, other_xdg_output).contains(&1));
}

#[test]
fn disconnecting_a_client_with_thousands_of_selection_devices_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let seat = f.state.seat_state().new_wl_seat(&dh, "test");
    f.state.data_device = Some(DataDeviceState::new::<State>(&dh));
    f.state.ext_data_control = Some(ext_data_control::DataControlState::new::<State, _>(
        &dh,
        None,
        |_| true,
    ));
    f.state.wlr_data_control = Some(wlr_data_control::DataControlState::new::<State, _>(
        &dh,
        None,
        |_| true,
    ));
    f.state.primary_selection = Some(primary_selection::PrimarySelectionState::new::<State>(&dh));
    let bind_all = |f: &mut Fixture| {
        (
            f.bind_global::<WlSeat>(5).id().protocol_id(),
            f.bind_global::<WlDataDeviceManager>(3).id().protocol_id(),
            f.bind_global::<ExtDataControlManagerV1>(1).id().protocol_id(),
            f.bind_global::<ZwlrDataControlManagerV1>(2).id().protocol_id(),
            f.bind_global::<ZwpPrimarySelectionDeviceManagerV1>(1)
                .id()
                .protocol_id(),
        )
    };
    // Every manager creates a device with get_data_device(id, seat), opcode 1.
    let device = |f: &mut Fixture, manager: u32, seat: u32| {
        let id = f.new_id();
        f.request(manager, 1, &[id, seat]);
        id
    };

    let (flood_seat, core, ext, wlr, primary) = bind_all(&mut f);
    let core_devices = create_many(&mut f, MANY, |f| device(f, core, flood_seat));
    // A new data-control device is sent the current selection alone.
    test_counters::reset();
    let ext_devices = create_many(&mut f, MANY, |f| device(f, ext, flood_seat));
    let wlr_devices = create_many(&mut f, MANY, |f| device(f, wlr, flood_seat));
    let primary_devices = create_many(&mut f, MANY, |f| device(f, primary, flood_seat));
    let creation_visits = test_counters::read().1;
    assert!(creation_visits < MANY, "creation visited {creation_visits} entries");
    // wl_data_device.release, and destroy for both data-control devices and
    // the primary selection device.
    assert_eq!(send_counted(&mut f, &core_devices[..DESTROYED], 2), 0);
    assert_eq!(send_counted(&mut f, &ext_devices[..DESTROYED], 1), 0);
    assert_eq!(send_counted(&mut f, &wlr_devices[..DESTROYED], 1), 0);
    assert_eq!(send_counted(&mut f, &primary_devices[..DESTROYED], 1), 0);
    let remaining = 4 * (MANY - DESTROYED);
    let known = || {
        seat.user_data()
            .get::<RefCell<SeatData<()>>>()
            .unwrap()
            .borrow()
            .device_count()
    };
    assert_eq!(known(), remaining);

    let mut aside = f.connect();
    let (other_seat, core, ext, wlr, primary) = bind_all(&mut f);
    let other_core = device(&mut f, core, other_seat);
    let other_ext = device(&mut f, ext, other_seat);
    let other_wlr = device(&mut f, wlr, other_seat);
    let _other_primary = device(&mut f, primary, other_seat);
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), remaining);
    f.swap_connection(&mut aside);
    assert_eq!(known(), 4);

    set_data_device_focus(&dh, &seat, Some(f.client.clone()));
    f.events();
    set_data_device_selection(&dh, &seat, vec!["text/plain".into()], ());
    refresh_data_control_clipboard(&dh, &seat, |_| true);
    let events = f.events();
    // data_offer, then wl_data_device.selection (5) or the data-control
    // devices' selection (1).
    assert_eq!(opcodes(&events, other_core), vec![0, 5]);
    assert_eq!(opcodes(&events, other_ext), vec![0, 1]);
    assert_eq!(opcodes(&events, other_wlr), vec![0, 1]);
}

#[test]
fn data_control_clipboard_offers_reach_only_permitted_clients_and_stay_per_client() {
    for use_wlr in [false, true] {
        let mut f = Fixture::new();
        let dh = f.handle();
        let seat = f.state.seat_state().new_wl_seat(&dh, "test");
        f.state.data_device = Some(DataDeviceState::new::<State>(&dh));
        f.state.ext_data_control = Some(ext_data_control::DataControlState::new::<State, _>(
            &dh,
            None,
            |_| true,
        ));
        f.state.wlr_data_control = Some(wlr_data_control::DataControlState::new::<State, _>(
            &dh,
            None,
            |_| true,
        ));
        set_data_device_selection(&dh, &seat, vec!["text/plain".into()], ());

        let wl_seat = f.bind_global::<WlSeat>(5).id().protocol_id();
        let manager = if use_wlr {
            f.bind_global::<ZwlrDataControlManagerV1>(2).id().protocol_id()
        } else {
            f.bind_global::<ExtDataControlManagerV1>(1).id().protocol_id()
        };
        let create_device = |f: &mut Fixture| {
            let id = f.new_id();
            f.request(manager, 1, &[id, wl_seat]);
            id
        };

        // A refused client's new device gets one empty selection (offer id 0).
        f.state.refuse_data_control = true;
        let first = create_device(&mut f);
        let events = f.events();
        assert_eq!(opcodes(&events, first), vec![1]);
        let selection_event = events
            .iter()
            .find(|event| event.object == first && event.opcode == 1)
            .unwrap();
        assert_eq!(new_id(selection_event), 0);

        // Two clipboard changes and a refusing refresh send it nothing.
        set_data_device_selection(&dh, &seat, vec!["text/plain".into()], ());
        set_data_device_selection(&dh, &seat, vec!["text/html".into()], ());
        refresh_data_control_clipboard(&dh, &seat, |_| false);
        assert!(opcodes(&f.events(), first).is_empty());

        // An allowing refresh sends one offer and one non-empty selection.
        refresh_data_control_clipboard(&dh, &seat, |_| true);
        let events = f.events();
        assert_eq!(opcodes(&events, first), vec![0, 1]);
        let selection_event = events
            .iter()
            .find(|event| event.object == first && event.opcode == 1)
            .unwrap();
        assert_ne!(new_id(selection_event), 0);

        // A second refresh with nothing changed sends nothing and does not
        // evaluate the permission predicate.
        let calls = Cell::new(0usize);
        refresh_data_control_clipboard(&dh, &seat, |_| {
            calls.set(calls.get() + 1);
            true
        });
        assert_eq!(calls.get(), 0);
        assert!(opcodes(&f.events(), first).is_empty());

        // A second device made while allowed gets the offer alone; the first
        // device is already up to date and hears nothing.
        f.state.refuse_data_control = false;
        let second = create_device(&mut f);
        let events = f.events();
        assert!(opcodes(&events, first).is_empty());
        assert_eq!(opcodes(&events, second), vec![0, 1]);

        // A third device made while refused gets one empty selection; the next
        // allowing refresh shows the clipboard although nothing was copied.
        f.state.refuse_data_control = true;
        let third = create_device(&mut f);
        let events = f.events();
        assert!(opcodes(&events, first).is_empty());
        assert!(opcodes(&events, second).is_empty());
        assert_eq!(opcodes(&events, third), vec![1]);
        let selection_event = events
            .iter()
            .find(|event| event.object == third && event.opcode == 1)
            .unwrap();
        assert_eq!(new_id(selection_event), 0);

        refresh_data_control_clipboard(&dh, &seat, |_| true);
        let events = f.events();
        assert_eq!(opcodes(&events, third), vec![0, 1]);

        // With MANY devices owned by one client, a refresh evaluates the
        // predicate once for the client, not once per device.
        f.state.refuse_data_control = true;
        let _many = create_many(&mut f, MANY, create_device);
        set_data_device_selection(&dh, &seat, vec!["text/plain".into()], ());
        let calls = Cell::new(0usize);
        refresh_data_control_clipboard(&dh, &seat, |_| {
            calls.set(calls.get() + 1);
            false
        });
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn disconnecting_a_client_with_thousands_of_text_inputs_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let seat = f.state.seat_state().new_wl_seat(&dh, "test");
    TextInputManagerState::new::<State>(&dh);
    let bind_all = |f: &mut Fixture| {
        (
            f.bind_global::<WlSeat>(5).id().protocol_id(),
            f.bind_global::<ZwpTextInputManagerV3>(1).id().protocol_id(),
        )
    };
    // zwp_text_input_manager_v3.get_text_input(id, seat).
    let text_input = |f: &mut Fixture, manager: u32, seat: u32| {
        let id = f.new_id();
        f.request(manager, 1, &[id, seat]);
        id
    };

    let (flood_seat, manager) = bind_all(&mut f);
    let text_inputs = create_many(&mut f, MANY, |f| text_input(f, manager, flood_seat));
    // A request on a text input finds its instance by id:
    // zwp_text_input_v3.commit.
    assert_eq!(send_counted(&mut f, &text_inputs, 7), 0);
    // zwp_text_input_v3.destroy.
    assert_eq!(send_counted(&mut f, &text_inputs[..DESTROYED], 0), 0);
    let handle = seat.user_data().get::<TextInputHandle>().unwrap().clone();
    assert_eq!(handle.instance_counts(), (MANY - DESTROYED, 1));

    let mut aside = f.connect();
    let surface = f.surface();
    let (other_seat, manager) = bind_all(&mut f);
    let other_text_input = text_input(&mut f, manager, other_seat);
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), MANY - DESTROYED);
    f.swap_connection(&mut aside);
    assert_eq!(handle.instance_counts(), (1, 1));

    handle.set_focus(Some(surface));
    handle.enter();
    // zwp_text_input_v3.enter.
    assert_eq!(opcodes(&f.events(), other_text_input), vec![0]);
}

#[test]
fn disconnecting_a_client_with_thousands_of_seats_and_touches_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let mut seat = f.state.seat_state().new_wl_seat(&dh, "test");
    let touch = seat.add_touch();

    let seats = create_many(&mut f, MANY, |f| f.bind_global::<WlSeat>(5).id().protocol_id());
    let first_seat = seats[0];
    // wl_seat.get_touch.
    let touches = create_many(&mut f, MANY, |f| {
        let id = f.new_id();
        f.request(first_seat, 2, &[id]);
        id
    });
    // wl_seat.release and wl_touch.release.
    assert_eq!(send_counted(&mut f, &seats[1..=DESTROYED], 3), 0);
    assert_eq!(send_counted(&mut f, &touches[..DESTROYED], 0), 0);
    let remaining = 2 * (MANY - DESTROYED);
    let known = || {
        (
            seat.arc.inner.lock().unwrap().known_seats.len(),
            touch.known_instances.lock().unwrap().len(),
        )
    };
    assert_eq!(known(), (MANY - DESTROYED, MANY - DESTROYED));

    let mut aside = f.connect();
    let surface = f.surface();
    let other_seat = f.bind_global::<WlSeat>(5);
    let other_touch = f.new_id();
    f.request(other_seat.id().protocol_id(), 2, &[other_touch]);
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), remaining);
    f.swap_connection(&mut aside);
    assert_eq!(known(), (1, 1));
    assert!(seat.owns(&other_seat));

    // A new capability reaches the remaining wl_seat.
    seat.add_keyboard(XkbConfig::default(), 200, 25).unwrap();
    touch.down(
        &mut f.state,
        Some((surface, (0.0, 0.0).into())),
        &DownEvent {
            slot: Some(0).into(),
            location: (5.0, 5.0).into(),
            serial: Serial::from(3),
            time: 1,
        },
    );
    let events = f.events();
    // wl_seat.capabilities and wl_touch.down.
    assert_eq!(opcodes(&events, other_seat.id().protocol_id()), vec![0]);
    assert_eq!(opcodes(&events, other_touch), vec![0]);
}

#[test]
fn disconnecting_a_client_with_thousands_of_pointer_extensions_keeps_the_other_client() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let mut seat = f.state.seat_state().new_wl_seat(&dh, "test");
    let pointer = seat.add_pointer();
    RelativePointerManagerState::new::<State>(&dh);
    PointerGesturesState::new::<State>(&dh);
    let bind_all = |f: &mut Fixture| {
        let seat = f.bind_global::<WlSeat>(5).id().protocol_id();
        let wl_pointer = f.new_id();
        f.request(seat, 0, &[wl_pointer]);
        (
            wl_pointer,
            f.bind_global::<ZwpRelativePointerManagerV1>(1).id().protocol_id(),
            f.bind_global::<ZwpPointerGesturesV1>(3).id().protocol_id(),
        )
    };
    // Each request takes (new_id, wl_pointer).
    let create = |f: &mut Fixture, manager: u32, opcode: u16, wl_pointer: u32| {
        let id = f.new_id();
        f.request(manager, opcode, &[id, wl_pointer]);
        id
    };

    let (wl_pointer, relative, gestures) = bind_all(&mut f);
    // get_relative_pointer, get_swipe_gesture, get_pinch_gesture and
    // get_hold_gesture.
    let lists = [(relative, 1), (gestures, 0), (gestures, 1), (gestures, 3)].map(|(manager, opcode)| {
        create_many(&mut f, MANY, |f| create(f, manager, opcode, wl_pointer))
    });
    for ids in &lists {
        // Every one of these objects is destroyed by opcode 0.
        assert_eq!(send_counted(&mut f, &ids[..DESTROYED], 0), 0);
    }
    let remaining = 4 * (MANY - DESTROYED);
    let known = || {
        let gestures = &pointer.wp_pointer_gestures;
        [
            pointer.wp_relative.known_relative_pointers.lock().unwrap().len(),
            gestures.known_swipe_gestures.lock().unwrap().len(),
            gestures.known_pinch_gestures.lock().unwrap().len(),
            gestures.known_hold_gestures.lock().unwrap().len(),
        ]
    };
    assert_eq!(known(), [MANY - DESTROYED; 4]);

    let mut aside = f.connect();
    let surface = f.surface();
    let (other_pointer, relative, gestures) = bind_all(&mut f);
    let other_relative = create(&mut f, relative, 1, other_pointer);
    let other_swipe = create(&mut f, gestures, 0, other_pointer);
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), remaining);
    f.swap_connection(&mut aside);
    assert_eq!(known(), [1, 1, 0, 0]);

    pointer.motion(
        &mut f.state,
        Some((surface.clone(), (0.0, 0.0).into())),
        &MotionEvent {
            location: (5.0, 5.0).into(),
            serial: Serial::from(4),
            time: 1,
        },
    );
    pointer.relative_motion(
        &mut f.state,
        Some((surface, (0.0, 0.0).into())),
        &RelativeMotionEvent {
            delta: (1.0, 1.0).into(),
            delta_unaccel: (1.0, 1.0).into(),
            utime: 2,
        },
    );
    pointer.gesture_swipe_begin(
        &mut f.state,
        &GestureSwipeBeginEvent {
            serial: Serial::from(5),
            time: 3,
            fingers: 3,
        },
    );
    let events = f.events();
    // relative_motion and the swipe gesture's begin.
    assert_eq!(opcodes(&events, other_relative), vec![0]);
    assert_eq!(opcodes(&events, other_swipe), vec![0]);
}

#[test]
fn disconnecting_a_client_with_thousands_of_tablet_objects_keeps_the_other_clients_first_tablet() {
    let mut f = Fixture::new();
    let dh = f.handle();
    let seat = f.state.seat_state().new_wl_seat(&dh, "test");
    TabletManagerState::new::<State>(&dh);
    let tablet_seat = seat.tablet_seat();
    let tablet = tablet_seat.add_tablet::<State>(
        &dh,
        &TabletDescriptor {
            name: "tablet".into(),
            usb_id: None,
            syspath: None,
        },
    );
    let tool = tablet_seat.add_tool::<State>(
        &mut f.state,
        &dh,
        &TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 1,
            hardware_id_wacom: 0,
            capabilities: TabletToolCapabilities::empty(),
        },
    );
    let bind_all = |f: &mut Fixture| {
        (
            f.bind_global::<WlSeat>(5).id().protocol_id(),
            f.bind_global::<ZwpTabletManagerV2>(1).id().protocol_id(),
        )
    };
    // zwp_tablet_manager_v2.get_tablet_seat, answered by the seat's
    // tablet_added and tool_added events.
    let add_tablet_seat = |f: &mut Fixture, manager: u32, seat: u32| {
        let id = f.new_id();
        f.request(manager, 0, &[id, seat]);
        let events = f.events();
        let added = |opcode| {
            new_id(
                events
                    .iter()
                    .find(|event| event.object == id && event.opcode == opcode)
                    .unwrap(),
            )
        };
        (id, added(0), added(1))
    };
    let flood = |f: &mut Fixture, count: usize, manager: u32, seat: u32| {
        (0..count)
            .map(|_| add_tablet_seat(f, manager, seat))
            .collect::<Vec<_>>()
    };

    // The flooding client's first objects precede the other client's first
    // tablet seat in every list; its later ones precede the second.
    let (flood_seat, flood_manager) = bind_all(&mut f);
    let mut flooded = flood(&mut f, DESTROYED, flood_manager, flood_seat);
    let mut aside = f.connect();
    let surface = f.surface();
    let (other_seat, other_manager) = bind_all(&mut f);
    let (_, first_tablet, first_tool) = add_tablet_seat(&mut f, other_manager, other_seat);
    f.swap_connection(&mut aside);
    flooded.extend(flood(&mut f, MANY - DESTROYED, flood_manager, flood_seat));
    f.swap_connection(&mut aside);
    add_tablet_seat(&mut f, other_manager, other_seat);
    f.swap_connection(&mut aside);

    // Destroying the earliest objects keeps the order of the rest:
    // zwp_tablet_seat_v2.destroy, zwp_tablet_v2.destroy and
    // zwp_tablet_tool_v2.destroy.
    let early = &flooded[..DESTROYED];
    let ids = |pick: fn(&(u32, u32, u32)) -> u32| early.iter().map(pick).collect::<Vec<_>>();
    assert_eq!(send_counted(&mut f, &ids(|seat| seat.0), 0), 0);
    assert_eq!(send_counted(&mut f, &ids(|seat| seat.1), 0), 0);
    assert_eq!(send_counted(&mut f, &ids(|seat| seat.2), 1), 0);
    let known = || {
        [
            tablet_seat.inner.lock().unwrap().instances.len(),
            tablet.inner.lock().unwrap().instances.len(),
            tool.inner.lock().unwrap().instances.len(),
        ]
    };
    assert_eq!(known(), [MANY - DESTROYED + 2; 3]);

    assert_keyed_teardown(disconnect_counted(&mut f), 3 * (MANY - DESTROYED));
    f.swap_connection(&mut aside);
    assert_eq!(known(), [2; 3]);

    tool.proximity_in(
        (5.0, 5.0).into(),
        (surface.clone(), (0.0, 0.0).into()),
        &tablet,
        Serial::from(6),
        1,
    );
    let events = f.events();
    // zwp_tablet_tool_v2.proximity_in(serial, tablet, surface) reaches the
    // other client's first tool and names its first tablet.
    let proximity = events
        .iter()
        .find(|event| event.opcode == 6)
        .expect("proximity_in");
    assert_eq!(proximity.object, first_tool);
    assert_eq!(
        u32::from_ne_bytes(proximity.payload[4..8].try_into().unwrap()),
        first_tablet
    );
}

#[test]
fn disconnecting_a_client_with_thousands_of_subsurfaces_keeps_stacking_order() {
    let mut f = Fixture::new();
    // Each child surface precedes its parent and its wl_subsurface, so the
    // teardown destroys children while their parent still lists them.
    let children = (0..MANY).map(|_| f.surface()).collect::<Vec<_>>();
    let parent = f.surface();
    let subcompositor = f.bind_global::<WlSubcompositor>(1).id().protocol_id();
    // wl_subcompositor.get_subsurface(id, surface, parent).
    let attach = |f: &mut Fixture, child: &WlSurface, parent: &WlSurface| {
        let id = f.new_id();
        f.request(
            subcompositor,
            1,
            &[id, child.id().protocol_id(), parent.id().protocol_id()],
        );
        id
    };
    let mut pending = children.iter();
    let subsurfaces = create_many(&mut f, MANY, |f| attach(f, pending.next().unwrap(), &parent));

    // wl_subsurface.destroy on every sixth child.
    let detached = subsurfaces.iter().copied().step_by(6).collect::<Vec<_>>();
    assert_eq!(send_counted(&mut f, &detached, 0), 0);
    let mut stacking = children
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 6 != 0)
        .map(|(_, child)| child.clone())
        .collect::<Vec<_>>();
    assert_eq!(get_children(&parent), stacking);

    // wl_subsurface.place_above and place_below keep their meaning among the
    // remaining children.
    let top = children[MANY - 1].clone();
    f.request(subsurfaces[1], 2, &[top.id().protocol_id()]);
    stacking.retain(|child| child != &children[1]);
    stacking.push(children[1].clone());
    f.request(subsurfaces[MANY - 1], 3, &[children[2].id().protocol_id()]);
    stacking.retain(|child| child != &top);
    let below = stacking.iter().position(|child| child == &children[2]).unwrap();
    stacking.insert(below, top);
    f.events();
    assert_eq!(get_children(&parent), stacking);

    let mut aside = f.connect();
    let other_child = f.surface();
    let other_parent = f.surface();
    let other_subcompositor = f.bind_global::<WlSubcompositor>(1).id().protocol_id();
    let other_subsurface = f.new_id();
    f.request(
        other_subcompositor,
        1,
        &[
            other_subsurface,
            other_child.id().protocol_id(),
            other_parent.id().protocol_id(),
        ],
    );
    f.events();

    f.swap_connection(&mut aside);
    assert_keyed_teardown(disconnect_counted(&mut f), stacking.len());
    f.swap_connection(&mut aside);
    assert_eq!(get_children(&other_parent), vec![other_child]);
}

#[test]
fn disconnecting_a_client_with_thousands_of_dmabuf_feedbacks_keeps_the_other_client() {
    use super::dmabuf::SurfaceDmabufFeedbackState;
    use crate::backend::allocator::Fourcc;
    use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
    // Requests of zwp_linux_dmabuf_v1, and the feedback's destroy and done.
    const GET_DEFAULT_FEEDBACK: u16 = 2;
    const GET_SURFACE_FEEDBACK: u16 = 3;
    const DESTROY: u16 = 0;
    const DONE: u16 = 0;

    let mut f = Fixture::new();
    let global = f.dmabuf_global(&Fixture::dmabuf_feedback(&[Fourcc::Argb8888]));
    let surface_feedback_count = |surface: &WlSurface| {
        crate::wayland::compositor::with_states(surface, |states| {
            SurfaceDmabufFeedbackState::from_states(states).and_then(|state| state.known_instances())
        })
    };

    let flood_dmabuf = f.bind_global::<ZwpLinuxDmabufV1>(5).id().protocol_id();
    let _defaults = create_many(&mut f, MANY, |f| {
        let id = f.new_id();
        f.request(flood_dmabuf, GET_DEFAULT_FEEDBACK, &[id]);
        id
    });
    let flood_surface = f.surface();
    let flood_surface_id = flood_surface.id().protocol_id();
    let surface_feedbacks = create_many(&mut f, MANY, |f| {
        let id = f.new_id();
        f.request(flood_dmabuf, GET_SURFACE_FEEDBACK, &[id, flood_surface_id]);
        id
    });
    assert_eq!(f.state.dmabuf.known_default_feedbacks(&global), MANY);

    // Destroyed by request, each is removed from the surface's map by key.
    let visits = send_counted(&mut f, &surface_feedbacks[..DESTROYED], DESTROY);
    let (removals, _) = test_counters::read();
    assert_eq!(removals, DESTROYED, "one keyed removal per destroyed object");
    assert!(
        visits <= 4 * DESTROYED + 32,
        "destroying {DESTROYED} feedback objects visited {visits} entries"
    );
    assert_eq!(surface_feedback_count(&flood_surface), Some(MANY - DESTROYED));

    let mut flooding = f.connect();
    let dmabuf = f.bind_global::<ZwpLinuxDmabufV1>(5).id().protocol_id();
    let default = f.new_id();
    f.request(dmabuf, GET_DEFAULT_FEEDBACK, &[default]);
    let surface = f.surface();
    let surface_feedback = f.new_id();
    f.request(dmabuf, GET_SURFACE_FEEDBACK, &[surface_feedback, surface.id().protocol_id()]);
    f.events();

    f.swap_connection(&mut flooding);
    let (removals, visits) = disconnect_counted(&mut f);
    f.swap_connection(&mut flooding);
    // Every default feedback object is removed by key; a surface feedback
    // object goes with its surface's state when the surface goes first.
    assert!(
        (MANY..=2 * MANY - DESTROYED).contains(&removals),
        "{removals} keyed removals for {MANY} default and {} surface feedback objects",
        MANY - DESTROYED
    );
    assert!(
        visits <= 4 * (2 * MANY - DESTROYED) + 32,
        "teardown of {} feedback objects visited {visits} entries",
        2 * MANY - DESTROYED
    );
    assert_eq!(f.state.dmabuf.known_default_feedbacks(&global), 1);
    assert_eq!(surface_feedback_count(&surface), Some(1));

    // A changed default feedback still reaches the client that stays.
    let changed = Fixture::dmabuf_feedback(&[Fourcc::Argb8888, Fourcc::Xrgb8888]);
    f.state.dmabuf.set_default_feedback(&global, &changed);
    assert!(
        opcodes(&f.events(), default).contains(&DONE),
        "the remaining client was not told of the changed feedback"
    );
}
