//! The toolkit's half: every Wayland handler a window has, answered once.

use seeddesk_app_ui::host_card_protocol::{
    seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1 as HostCardManager,
    seeddesk_host_card_v1::SeeddeskHostCardV1 as HostCard,
};
use seeddesk_app_ui::hosted_content_protocol::seeddesk_hosted_content_manager_v1::SeeddeskHostedContentManagerV1 as HostedContentManager;
use seeddesk_app_ui::clipboard::{
    self, Clipboard, DeviceData, ManagerData as ClipboardManagerData, OfferData, SourceData,
};
use seeddesk_app_ui::stall::FrameTrigger;
use seeddesk_app_ui::widget_inspector_protocol::{
    seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager,
    seeddesk_widget_inspector_v1::{self, SeeddeskWidgetInspectorV1 as WidgetInspector},
};
use seeddesk_app_ui::ActivationRequest;
use smithay_client_toolkit::activation::{ActivationHandler, RequestData};
use smithay_client_toolkit::compositor::CompositorHandler;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::protocol::{
    wl_data_device::WlDataDevice, wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer, wl_data_source::WlDataSource, wl_keyboard::WlKeyboard,
    wl_output::Transform, wl_output::WlOutput, wl_pointer::WlPointer, wl_seat::WlSeat,
    wl_surface::WlSurface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use std::os::fd::AsFd;
use smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2::{self, ZxdgExportedV2},
    zxdg_exporter_v2::ZxdgExporterV2,
};
use smithay_client_toolkit::reexports::protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use smithay_client_toolkit::reexports::protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::ZwpConfinedPointerV1, zwp_locked_pointer_v1::ZwpLockedPointerV1,
};
use smithay_client_toolkit::reexports::protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::ZwpRelativePointerV1;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers, RepeatInfo,
};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::pointer_constraints::PointerConstraintsHandler;
use smithay_client_toolkit::seat::relative_pointer::{RelativeMotionEvent, RelativePointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::window::{Window as XdgWindow, WindowConfigure, WindowHandler};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};

use super::{
    carry, Application, PointerEvent as WindowPointerEvent, Shell, Turn, WindowId, MAXIMUM_SCALE,
};

/// The latest edition of **Point at...**'s protocol the shell speaks.
pub(super) const INSPECTOR_VERSION: u32 = 9;

/// The inspector manager's user data.
pub struct ManagerData;
pub struct InspectorData(pub(super) WindowId);
pub struct IdleData;
pub struct HostCardData;

impl<A: Application> KeyboardHandler for Shell<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        surface: &WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        let Some(window) = self.desk.window_of(surface) else {
            return;
        };
        self.desk.serial = serial;
        self.desk.input.clipboard.serial(serial);
        self.keyboard_entered(window, true);
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        surface: &WlSurface,
        _: u32,
    ) {
        // Every held key is released when focus leaves, so a modifier that
        // was down is not still down when the window is come back to, and a
        // held key does not keep typing into a window that lost the keyboard.
        self.desk.modifiers = Modifiers::default();
        self.desk.repeat.cancel();
        let Some(window) = self.desk.window_of(surface) else {
            return;
        };
        self.keyboard_entered(window, false);
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        // A selection is offered with the serial of the press that asked for
        // it, so the compositor can tell it apart from one made by a window
        // nobody was typing in.
        self.desk.serial = serial;
        self.desk.pressed = serial;
        self.desk.input.clipboard.serial(serial);
        let now = self.desk.now();
        self.desk.repeat.pressed(&event, now);
        self.key_pressed(&event, false);
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.desk.repeat.repeated_by_compositor();
        self.key_pressed(&event, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.desk.serial = serial;
        self.desk.input.clipboard.serial(serial);
        self.desk.repeat.released(event.raw_code);
        self.key_released(&event);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        raw: RawModifiers,
        layout: u32,
    ) {
        self.desk.modifiers = modifiers;
        self.desk.command_modifiers_changed(raw, layout);
        // A held key's text belonged to the modifiers it went down with.
        self.desk.repeat.cancel();
        // Which of the keymap's layouts is typing arrives with the modifiers,
        // because that is what switching layouts is on the wire.
        if self
            .app
            .modifiers_changed(&mut self.desk, modifiers, layout)
        {
            self.desk.redraw_all();
        }
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        info: RepeatInfo,
    ) {
        self.desk.repeat.info_changed(info);
    }

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        let text = keymap.as_string();
        self.desk.command_keymap_changed(&text);
        self.desk.repeat.keymap_changed(&keymap);
        if self.app.keymap_changed(&mut self.desk, &text) {
            self.desk.redraw_all();
        }
    }
}

impl<A: Application> SeatHandler for Shell<A> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.desk.wire().seats
    }

    fn new_seat(&mut self, _: &Connection, queue: &QueueHandle<Self>, seat: WlSeat) {
        self.seat_added(queue, &seat);
    }

    fn new_capability(
        &mut self,
        _: &Connection,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        self.seat_added(queue, &seat);
        let name = self.desk.component.id().to_owned();
        let wire = self.desk.wire();
        match capability {
            Capability::Pointer if !wire.cursor.is_acquired() => {
                match wire.cursor.acquire(&mut wire.seats, queue, &seat) {
                    Ok(()) => {
                        if let Some(pointer) = wire.cursor.pointer().cloned() {
                            wire.gestures.acquire(&pointer, queue);
                        }
                        if self.app.pointer_added(&mut self.desk) {
                            self.desk.redraw_all();
                        }
                    }
                    Err(error) => eprintln!("{name}: this seat has no usable pointer: {error}"),
                }
            }
            Capability::Keyboard if wire.keyboard.is_none() => {
                // Held keys repeat through the loop's own timeout
                // (`key_repeat`), never through a timer the keyboard owns.
                match wire.seats.get_keyboard(queue, &seat, None) {
                    Ok(keyboard) => wire.keyboard = Some(keyboard),
                    Err(error) => {
                        eprintln!("{name}: this seat has no usable keyboard: {error}");
                    }
                }
            }
            Capability::Touch if wire.touch.is_none() && wire.seat.as_ref() == Some(&seat) => {
                wire.touch = Some(seat.get_touch(queue, ()));
            }
            _ => {}
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Pointer => self.pointer_removed(),
            Capability::Keyboard => self.keyboard_removed(),
            Capability::Touch if self.desk.wire().seat.as_ref() == Some(&seat) => {
                self.touch_removed()
            }
            _ => {}
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: WlSeat) {
        if self.desk.wire().seat.as_ref() != Some(&seat) {
            return;
        }
        // A seat that goes away takes its capabilities with it, whether or
        // not it said so first, and the clipboard and drags it carried.
        self.touch_removed();
        self.tablet_seat_removed();
        self.pointer_removed();
        self.keyboard_removed();
        self.desk.text_input.remove_seat(&seat);
        self.desk.input.reset_composition();
        self.desk.input.clipboard.release();
        self.desk.carry.seat_removed();
        self.desk.wire().seat = None;
    }
}

impl<A: Application> Shell<A> {
    /// The seat's clipboard and drag device, made once per seat.
    fn seat_added(&mut self, queue: &QueueHandle<Self>, seat: &WlSeat) {
        let wire = self.desk.wire();
        if wire.seat.as_ref() == Some(seat) {
            return;
        }
        if wire.seat.is_none() {
            wire.seat = Some(seat.clone());
            self.desk.text_input.add_seat(queue, seat);
            self.desk.input.clipboard.acquire(seat, queue);
            self.desk.carry.seat_added(seat, queue);
            self.tablet_seat_added(seat, queue);
        }
    }

    fn pointer_removed(&mut self) {
        // A pointer held still for a window goes with the pointer, and the
        // window is told, as it would be told by the compositor.
        if let Some(held) = self.desk.held_window() {
            self.desk.release_pointer();
            if self.app.pointer_held(&mut self.desk, held, false) {
                self.desk.redraw(held);
            }
        }
        let wire = self.desk.wire();
        if let Some(relative) = wire.relative_pointer.take() {
            relative.destroy();
        }
        wire.gestures.release();
        wire.cursor.release();
        self.mouse_lost();
    }

    fn keyboard_removed(&mut self) {
        if let Some(window) = self.desk.focus {
            self.cancel_text_input(window);
        }
        self.desk.repeat.cancel();
        self.desk.command_state = None;
        self.desk.modifiers = Modifiers::default();
        if let Some(window) = self.desk.focus.take() {
            self.cancel_contacts(window);
            if !A::ROUTES_ITS_OWN_FIELDS {
                let mut fields = self.app.fields(window);
                self.desk.input.focus(&mut fields, false);
            }
            if self.app.keyboard_focus(&mut self.desk, window, false) {
                self.desk.redraw(window);
            }
        }
        if let Some(keyboard) = self.desk.wire().keyboard.take() {
            keyboard.release();
            if self.app.keyboard_removed(&mut self.desk) {
                self.desk.redraw_all();
            }
        }
    }
}

impl<A: Application> PointerHandler for Shell<A> {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let Some(window) = self.desk.window_of(&event.surface) else {
                continue;
            };
            // A pinch names the window it is over, never where on it.
            let left = matches!(event.kind, PointerEventKind::Leave { .. });
            self.desk
                .wire()
                .gestures
                .pointer_at(window, (!left).then_some(event.position));
            self.pointer_arrived(window, &WindowPointerEvent::from_seat(event));
        }
    }
}

impl<A: Application> RelativePointerHandler for Shell<A> {
    fn relative_pointer_motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpRelativePointerV1,
        _: &WlPointer,
        event: RelativeMotionEvent,
    ) {
        let Some(window) = self.desk.held_window() else {
            return;
        };
        self.desk.note(window, FrameTrigger::Pointer);
        let turn = Turn {
            dx: event.delta.0,
            dy: event.delta.1,
            dx_unaccelerated: event.delta_unaccel.0,
            dy_unaccelerated: event.delta_unaccel.1,
        };
        if self.app.pointer_turned(&mut self.desk, window, turn) {
            self.desk.redraw(window);
        }
    }
}

impl<A: Application> PointerConstraintsHandler for Shell<A> {
    fn confined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpConfinedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
    }

    fn unconfined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpConfinedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
    }

    fn locked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        lock: &ZwpLockedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
        self.pointer_hold_changed(lock, true);
    }

    fn unlocked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        lock: &ZwpLockedPointerV1,
        _: &WlSurface,
        _: &WlPointer,
    ) {
        self.pointer_hold_changed(lock, false);
    }
}

impl<A: Application> Shell<A> {
    fn pointer_hold_changed(&mut self, lock: &ZwpLockedPointerV1, held: bool) {
        let Some(window) = self
            .desk
            .wire()
            .held
            .as_ref()
            .filter(|current| &current.lock == lock)
            .map(|current| current.window)
        else {
            return;
        };
        if self.app.pointer_held(&mut self.desk, window, held) {
            self.desk.redraw(window);
        }
        // What the pointer should look like changed without it doing
        // anything: an aim drawn by the window has no arrow over it.
        let shape = self.app.cursor(window);
        self.desk.show_cursor(shape);
    }
}

impl<A: Application> CompositorHandler for Shell<A> {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        factor: i32,
    ) {
        let scale = factor.clamp(1, MAXIMUM_SCALE);
        let Some(window) = self.desk.window_of(surface) else {
            carry::rescale_icon(self, surface, scale);
            return;
        };
        let now = self.desk.now();
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        state.retry_drawing(now);
        if state.scale == scale {
            return;
        }
        // Defer wl_surface.set_buffer_scale until committing the new-scale buffer so the old buffer
        // isn't misread.
        state.scale = scale;
        state.acquisition_changed();
        state.note(FrameTrigger::Window);
        self.app.scale_changed(&mut self.desk, window, scale);
        self.desk.redraw(window);
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, time: u32) {
        let Some(window) = self.desk.window_of(surface) else {
            return;
        };
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        state.frame_pending = false;
        // A closing window draws nothing more, so it hears of no frame.
        if state.closing {
            return;
        }
        self.app.frame_done(&mut self.desk, window, time);
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        output: &WlOutput,
    ) {
        let Some(wire) = self.desk.wire.as_deref() else {
            return;
        };
        for state in &mut self.desk.windows {
            if let Some(own) = state.on_screen_mut() {
                let own_surface = own.surface().clone();
                own.monitor
                    .surface_entered(&wire.outputs, surface, &own_surface, output);
            }
        }
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        output: &WlOutput,
    ) {
        let Some(wire) = self.desk.wire.as_deref() else {
            return;
        };
        for state in &mut self.desk.windows {
            if let Some(own) = state.on_screen_mut() {
                let own_surface = own.surface().clone();
                own.monitor
                    .surface_left(&wire.outputs, surface, &own_surface, output);
            }
        }
    }
}

impl<A: Application> OutputHandler for Shell<A> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.desk.wire().outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let Some(wire) = self.desk.wire.as_deref() else {
            return;
        };
        for state in &mut self.desk.windows {
            if let Some(own) = state.on_screen_mut() {
                own.monitor.output_changed(&wire.outputs, &output);
            }
        }
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let Some(wire) = self.desk.wire.as_deref() else {
            return;
        };
        for state in &mut self.desk.windows {
            if let Some(own) = state.on_screen_mut() {
                own.monitor.output_changed(&wire.outputs, &output);
            }
        }
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let Some(wire) = self.desk.wire.as_deref() else {
            return;
        };
        for state in &mut self.desk.windows {
            if let Some(own) = state.on_screen_mut() {
                own.monitor.output_destroyed(&wire.outputs, &output);
            }
        }
    }
}

impl<A: Application> WindowHandler for Shell<A> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &XdgWindow) {
        if let Some(window) = self.desk.window_of(window.wl_surface()) {
            self.close_request(window);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &XdgWindow,
        configure: WindowConfigure,
        _: u32,
    ) {
        let Some(window) = self.desk.window_of(window.wl_surface()) else {
            return;
        };
        let now = self.desk.now();
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        // A configure queued before the close was accepted is not answered.
        if state.closing {
            return;
        }
        state.retry_drawing(now);
        state.note(FrameTrigger::Window);
        // A size the compositor leaves open keeps the window's own: the one
        // it was opened with, or the one it was last given.
        let width = configure
            .new_size
            .0
            .and_then(|width| i32::try_from(width.get()).ok())
            .unwrap_or(state.size.0);
        let height = configure
            .new_size
            .1
            .and_then(|height| i32::try_from(height.get()).ok())
            .unwrap_or(state.size.1);
        state.commands.dismiss_help();
        state.maximized = configure.is_maximized();
        let size = (width.max(1), height.max(1));
        let tell = state.configured_at(size);
        // Clear frame_pending on configure: the compositor awaits a frame for this configure
        // regardless of the previous one.
        state.frame_pending = false;
        if tell {
            self.app.resized(&mut self.desk, window, size.0, size.1);
        }
        self.desk.redraw(window);
    }
}

impl<A: Application> ShmHandler for Shell<A> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.desk.wire().shm
    }
}

impl<A: Application> ActivationHandler for Shell<A> {
    type RequestUdata = ActivationRequest;

    fn new_token(&mut self, token: String, data: &RequestData<Self::RequestUdata>) {
        data.udata.complete(token);
    }
}

impl<A: Application> clipboard::Handler for Shell<A> {
    fn clipboard(&mut self) -> &mut Clipboard {
        &mut self.desk.input.clipboard
    }
}

/// Marks the manager that names the content of another launch a window shows.
pub(super) struct HostedContentData;

impl<A: Application> Dispatch<HostedContentManager, HostedContentData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &HostedContentManager,
        _: <HostedContentManager as Proxy>::Event,
        _: &HostedContentData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<WidgetInspectorManager, ManagerData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &WidgetInspectorManager,
        _: <WidgetInspectorManager as Proxy>::Event,
        _: &ManagerData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<WidgetInspector, InspectorData> for Shell<A> {
    fn event(
        state: &mut Self,
        proxy: &WidgetInspector,
        event: seeddesk_widget_inspector_v1::Event,
        data: &InspectorData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let window = data.0;
        match event {
            seeddesk_widget_inspector_v1::Event::ObservePointerTarget {
                enabled,
                observation,
            } => {
                state.observe_pointer_target(window, enabled == 1, observation);
            }
            seeddesk_widget_inspector_v1::Event::AssistPointer {
                request,
                observation,
                revision_hi,
                revision_lo,
                target,
                operation,
                control,
                x,
                y,
            } => {
                use seeddesk_ui::accessibility::pointer::{PointerControl, PointerOperation};
                let accepted = PointerControl::from_wire(control).is_some_and(|control| {
                    PointerOperation::from_wire(operation).is_some_and(|operation| {
                        state.assisted_pointer_action(
                            window,
                            observation,
                            &target,
                            (u64::from(revision_hi) << 32) | u64::from(revision_lo),
                            control,
                            operation,
                            (x, y),
                        )
                    })
                });
                if request != 0
                    || (!accepted
                        && operation
                            == seeddesk_ui::accessibility::pointer::PointerOperation::Motion as u32)
                {
                    proxy.assist_pointer_result(request, u32::from(accepted));
                }
            }
            seeddesk_widget_inspector_v1::Event::ObserveTargetGeometry {
                enabled,
                observation,
            } => {
                state.observe_target_geometry(window, enabled != 0, observation);
            }
            seeddesk_widget_inspector_v1::Event::Inspect { query, x, y } => {
                state.desk.note(window, FrameTrigger::Inspection);
                let answer = state
                    .desk
                    .windows
                    .iter()
                    .find(|shown| shown.id == window)
                    .and_then(|shown| {
                        crate::commands::inventory::inspect_window(
                            &mut state.app,
                            &state.desk,
                            window,
                            &shown.commands,
                            shown.size,
                            x,
                            y,
                        )
                    });
                seeddesk_app_ui::reply_inspection!(proxy, query, answer);
            }
            seeddesk_widget_inspector_v1::Event::Inventory { query, max_nodes } => {
                let _appearance = state.desk.card_appearance(window);
                if let Some(shown) = state
                    .desk
                    .windows
                    .iter()
                    .find(|s| s.id == window && s.commands.mode.is_some())
                {
                    let table = crate::commands::for_window(&state.app, window);
                    let area = crate::geom::Rect::new(0, 0, shown.size.0, shown.size.1);
                    seeddesk_app_ui::reply_inventory!(
                        proxy,
                        query,
                        shown.commands.inventory(&table, area, max_nodes)
                    );
                } else if let Some(area) = state.app.command_toolbar(window) {
                    let table = crate::commands::for_window(&state.app, window);
                    let base = state.app.inventory(&state.desk, window, max_nodes);
                    let shown = state.desk.windows.iter().find(|s| s.id == window).unwrap();
                    seeddesk_app_ui::reply_inventory!(
                        proxy,
                        query,
                        shown
                            .commands
                            .toolbar_inventory(base, &table, area, max_nodes)
                    );
                } else {
                    seeddesk_app_ui::reply_inventory!(
                        proxy,
                        query,
                        state.app.inventory(&state.desk, window, max_nodes)
                    );
                }
            }
            seeddesk_widget_inspector_v1::Event::CallChunk { query, part } => {
                if let Some(shown) = state.desk.state_mut(window) {
                    let parts = match &mut shown.call_parts {
                        Some((pending, parts)) if *pending == query => parts,
                        slot => &mut slot.insert((query, String::new())).1,
                    };
                    if parts.len() + part.len() <= seeddesk_ui::app_calls::MAX_REQUEST_BYTES {
                        parts.push_str(&part);
                    } else {
                        // Too long to be a call: what it completes is refused.
                        parts.clear();
                        parts.push('\0');
                    }
                }
            }
            seeddesk_widget_inspector_v1::Event::CallFile {
                query,
                index,
                file,
                size_high,
                size_low,
                name,
            } => {
                if let Some(shown) = state.desk.state_mut(window) {
                    let files = match &mut shown.call_files {
                        Some((pending, files)) if *pending == query => files,
                        slot => &mut slot.insert((query, Vec::new())).1,
                    };
                    // More files than a call can name are refused with it.
                    if files.len() <= seeddesk_ui::app_calls::MAX_CALL_FILES {
                        files.push(crate::app_calls::PassedFile {
                            index,
                            file: std::fs::File::from(file),
                            size: (u64::from(size_high) << 32) | u64::from(size_low),
                            name,
                        });
                    }
                }
            }
            seeddesk_widget_inspector_v1::Event::Call { query, request } => {
                let shown = state.desk.state_mut(window);
                let (earlier, files) = shown.map_or_else(Default::default, |shown| {
                    (
                        shown
                            .call_parts
                            .take()
                            .filter(|(pending, _)| *pending == query)
                            .map(|(_, parts)| parts)
                            .unwrap_or_default(),
                        shown
                            .call_files
                            .take()
                            .filter(|(pending, _)| *pending == query)
                            .map(|(_, files)| files)
                            .unwrap_or_default(),
                    )
                });
                state.app_call_with_files(window, query, &(earlier + &request), files);
            }
            seeddesk_widget_inspector_v1::Event::PressOrigin { serial, own } => {
                state.press_answered(window, serial, own == 1);
            }
            // An event of a later protocol edition than the shell answers.
            _ => {}
        }
    }
}

/// Pictures must be sent as sealed memfds (compositor requirement).
pub(super) fn send_call_reply(
    inspector: &WidgetInspector,
    query: u32,
    reply: &seeddesk_ui::app_calls::Reply,
    picture: Option<&[u8]>,
) {
    if inspector.version() < seeddesk_ui::app_calls::FIRST_EDITION {
        return;
    }
    let Ok(payload) = serde_json::to_string(reply) else {
        inspector.call_unavailable(query);
        return;
    };
    if let Some(png) = picture {
        match sealed_picture(png) {
            Ok(file) => inspector.call_picture(query, file.as_fd(), png.len() as u32),
            Err(error) => {
                eprintln!(
                    "{}: cannot share an app-call picture: {error}",
                    env!("CARGO_PKG_NAME")
                );
                inspector.call_unavailable(query);
                return;
            }
        }
    }
    seeddesk_app_ui::inventory::send_parts(&payload, |part, last| {
        if last {
            inspector.call_result(query, part.to_owned());
        } else {
            inspector.call_result_chunk(query, part.to_owned());
        }
    });
}

fn sealed_picture(png: &[u8]) -> std::io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{MemfdFlags, SealFlags};
    use std::io::Write;
    let fd = rustix::fs::memfd_create(
        "seeddesk-app-call-picture",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let mut file = std::fs::File::from(fd);
    file.write_all(png)?;
    let fd = std::os::fd::OwnedFd::from(file);
    rustix::fs::fcntl_add_seals(
        &fd,
        SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
    )?;
    Ok(fd)
}

// ------------------------------------------------------------- idle inhibit

impl<A: Application> Dispatch<ZwpIdleInhibitManagerV1, IdleData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitManagerV1,
        _: <ZwpIdleInhibitManagerV1 as Proxy>::Event,
        _: &IdleData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<ZwpIdleInhibitorV1, IdleData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitorV1,
        _: <ZwpIdleInhibitorV1 as Proxy>::Event,
        _: &IdleData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub struct ExporterData;

pub struct ExportedData(pub(super) WindowId);

impl<A: Application> Dispatch<ZxdgExporterV2, ExporterData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZxdgExporterV2,
        _: <ZxdgExporterV2 as Proxy>::Event,
        _: &ExporterData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<ZxdgExportedV2, ExportedData> for Shell<A> {
    fn event(
        state: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        data: &ExportedData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.startup_window_exported(data.0, &handle);
        }
    }
}

impl<A: Application> Dispatch<HostCardManager, HostCardData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &HostCardManager,
        _: <HostCardManager as Proxy>::Event,
        _: &HostCardData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<HostCard, HostCardData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &HostCard,
        _: <HostCard as Proxy>::Event,
        _: &HostCardData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> ProvidesRegistryState for Shell<A> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.desk.wire().registry
    }

    registry_handlers![OutputState, SeatState];
}

delegate_dispatch2!(@<A: Application> Shell<A>);
delegate_registry!(@<A: Application> Shell<A>);

smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A: Application> Shell<A>: [WlDataDeviceManager: ClipboardManagerData] => Clipboard);
smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A: Application> Shell<A>: [WlDataDevice: DeviceData] => Clipboard);
smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A: Application> Shell<A>: [WlDataOffer: OfferData] => Clipboard);
smithay_client_toolkit::reexports::client::delegate_dispatch!(@<A: Application> Shell<A>: [WlDataSource: SourceData] => Clipboard);
