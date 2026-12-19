//! Keep a retained pointer's enter serial usable after physical focus returns.
//! Smithay's single last-enter serial follows the physical pointer; clients
//! whose enter was retained still hold their own earlier, surface-bound serial.
use super::*;
use smithay::reexports::wayland_protocols::wp::cursor_shape::v1::server::{
    wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::{self, WpCursorShapeManagerV1},
};
use smithay::reexports::wayland_server::protocol::{
    wl_keyboard::WlKeyboard,
    wl_pointer::{self, WlPointer},
    wl_seat::WlSeat,
    wl_touch::WlTouch,
};
use smithay::reexports::wayland_server::{delegate_dispatch, delegate_global_dispatch, WEnum};
use smithay::wayland::cursor_shape::CursorShapeDeviceUserData;
use smithay::wayland::seat::{
    KeyboardUserData, PointerUserData, SeatGlobalData, SeatUserData, TouchUserData,
    CURSOR_IMAGE_ROLE,
};

delegate_global_dispatch!(WaylandState: [WlSeat: SeatGlobalData<WaylandState>] => SeatState<WaylandState>);
delegate_dispatch!(WaylandState: [WlSeat: SeatUserData<WaylandState>] => SeatState<WaylandState>);
delegate_dispatch!(WaylandState: [WlKeyboard: KeyboardUserData<WaylandState>] => SeatState<WaylandState>);
delegate_dispatch!(WaylandState: [WlTouch: TouchUserData<WaylandState>] => SeatState<WaylandState>);
delegate_global_dispatch!(WaylandState: [WpCursorShapeManagerV1: ()] => CursorShapeManagerState);
delegate_dispatch!(WaylandState: [WpCursorShapeDeviceV1: CursorShapeDeviceUserData<WaylandState>] => CursorShapeManagerState);

/// Only devices created for the physical pointer may use its retained serials.
struct PhysicalCursorShape;

impl Dispatch<WpCursorShapeManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WpCursorShapeManagerV1,
        request: wp_cursor_shape_manager_v1::Request,
        data: &(),
        handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_cursor_shape_manager_v1::Request::GetPointer {
                cursor_shape_device,
                pointer,
            } if PointerHandle::from_resource(&pointer).as_ref() == Some(&state.pointer) => {
                init.init(cursor_shape_device, PhysicalCursorShape);
            }
            request => {
                <CursorShapeManagerState as Dispatch<WpCursorShapeManagerV1, (), Self>>::request(
                    state, client, resource, request, data, handle, init,
                );
            }
        }
    }
}

impl Dispatch<WlPointer, PointerUserData<Self>> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlPointer,
        request: wl_pointer::Request,
        data: &PointerUserData<Self>,
        handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_pointer::Request::SetCursor {
            serial,
            surface,
            hotspot_x,
            hotspot_y,
        } = &request
        {
            if PointerHandle::from_resource(resource).as_ref() == Some(&state.pointer)
                && state.retained_cursor_request(client, *serial)
            {
                let image = if let Some(surface) = surface {
                    if compositor::get_role(surface) != Some(CURSOR_IMAGE_ROLE)
                        && compositor::give_role(surface, CURSOR_IMAGE_ROLE).is_err()
                    {
                        resource.post_error(
                            wl_pointer::Error::Role,
                            "The cursor surface already has another role.",
                        );
                        return;
                    }
                    let scale = state.client_compositor_state(client).client_scale();
                    compositor::with_states(surface, |attributes| {
                        attributes
                            .data_map
                            .insert_if_missing_threadsafe(CursorImageSurfaceData::default);
                        attributes
                            .data_map
                            .get::<CursorImageSurfaceData>()
                            .expect("cursor attributes")
                            .lock()
                            .expect("cursor attributes")
                            .hotspot = SmithayPoint::from((
                            f64::from(*hotspot_x) / scale,
                            f64::from(*hotspot_y) / scale,
                        ))
                        .to_i32_round();
                    });
                    CursorImageStatus::Surface(surface.clone())
                } else {
                    CursorImageStatus::Hidden
                };
                let seat = state.seat.clone();
                state.cursor_image(&seat, image);
                return;
            }
        }
        <SeatState<Self> as Dispatch<WlPointer, PointerUserData<Self>, Self>>::request(
            state, client, resource, request, data, handle, init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &WlPointer,
        data: &PointerUserData<Self>,
    ) {
        <SeatState<Self> as Dispatch<WlPointer, PointerUserData<Self>, Self>>::destroyed(
            state, client, resource, data,
        );
    }
}

impl Dispatch<WpCursorShapeDeviceV1, PhysicalCursorShape> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WpCursorShapeDeviceV1,
        request: wp_cursor_shape_device_v1::Request,
        _data: &PhysicalCursorShape,
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let wp_cursor_shape_device_v1::Request::SetShape {
            serial,
            shape: WEnum::Value(shape),
        } = &request
        {
            let ordinary_enter = state.pointer.last_enter().map(u32::from) == Some(*serial)
                && state
                    .pointer
                    .current_focus()
                    .is_some_and(|target| target.client().as_ref() == Some(client));
            let grabbed = state
                .pointer
                .grab_start_data()
                .and_then(|grab| grab.focus)
                .is_some_and(|(target, _)| target.client().as_ref() == Some(client));
            if state.seat.get_pointer().as_ref() == Some(&state.pointer)
                && (grabbed || ordinary_enter || state.retained_cursor_request(client, *serial))
            {
                let seat = state.seat.clone();
                state.cursor_image(&seat, CursorImageStatus::Named(cursor_icon(*shape)));
            }
        }
    }
}

fn cursor_icon(shape: wp_cursor_shape_device_v1::Shape) -> CursorIcon {
    use wp_cursor_shape_device_v1::Shape;
    macro_rules! icons {
        ($($name:ident),* $(,)?) => { match shape { $(Shape::$name => CursorIcon::$name,)* _ => CursorIcon::Default } };
    }
    icons!(
        Default,
        ContextMenu,
        Help,
        Pointer,
        Progress,
        Wait,
        Cell,
        Crosshair,
        Text,
        VerticalText,
        Alias,
        Copy,
        Move,
        NoDrop,
        NotAllowed,
        Grab,
        Grabbing,
        EResize,
        NResize,
        NeResize,
        NwResize,
        SResize,
        SeResize,
        SwResize,
        WResize,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
        ColResize,
        RowResize,
        AllScroll,
        ZoomIn,
        ZoomOut,
        DndAsk,
        AllResize
    )
}
