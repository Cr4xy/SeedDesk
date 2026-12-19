use std::collections::{hash_map::Entry, HashMap};
use std::mem;
use std::sync::{Arc, Mutex};

use tracing::debug;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3,
};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::{protocol::wl_surface::WlSurface, Dispatch, Resource};

use crate::input::SeatHandler;
use crate::utils::{object_map::ObjectMap, Logical, Rectangle};
use crate::wayland::input_method::InputMethodHandle;

use super::TextInputManagerState;

#[derive(Default, Debug)]
pub(crate) struct TextInput {
    instances: ObjectMap<Instance>,
    // SeedDesk patch: the number of instances each client holds, so that
    // destroying one need not scan every client's instances for a sibling.
    instances_per_client: HashMap<ClientId, usize>,
    focus: Option<WlSurface>,
    active_text_input_id: Option<ObjectId>,
    // SeedDesk patch: committed current-owner geometry is useful even without
    // an input method. It carries no surrounding text or semantic inventory.
    cursor_rectangle: Option<Rectangle<i32, Logical>>,
    // SeedDesk patch: the active field's committed content type, so the
    // compositor can tell a password field without an input method. It is
    // the kind of field only, never its text.
    content_type: Option<(ContentHint, ContentPurpose)>,
}

impl TextInput {
    fn with_focused_client_all_text_inputs<F>(&mut self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface, u32),
    {
        if let Some(surface) = self.focus.as_ref().filter(|surface| surface.is_alive()) {
            for text_input in self.instances.values() {
                let instance_id = text_input.instance.id();
                if instance_id.same_client_as(&surface.id()) {
                    f(&text_input.instance, surface, text_input.serial);
                }
            }
        };
    }

    fn with_active_text_input<F>(&mut self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface, u32),
    {
        let active_id = match &self.active_text_input_id {
            Some(active_text_input_id) => active_text_input_id,
            None => return,
        };

        let surface = match self.focus.as_ref().filter(|surface| surface.is_alive()) {
            Some(surface) => surface,
            None => return,
        };

        let surface_id = surface.id();
        if let Some(text_input) = self
            .instances
            .get(active_id)
            .filter(|instance| instance.instance.id().same_client_as(&surface_id))
        {
            f(&text_input.instance, surface, text_input.serial);
        }
    }
}

/// Handle to text input instances
#[derive(Default, Debug, Clone)]
pub struct TextInputHandle {
    pub(crate) inner: Arc<Mutex<TextInput>>,
}

impl TextInputHandle {
    pub(super) fn add_instance(&self, instance: &ZwpTextInputV3, client: ClientId) {
        let mut inner = self.inner.lock().unwrap();
        inner.instances.insert(
            instance.id(),
            Instance {
                instance: instance.clone(),
                client: client.clone(),
                serial: 0,
                pending_state: Default::default(),
            },
        );
        *inner.instances_per_client.entry(client).or_default() += 1;
    }

    pub(super) fn enter_instance(&self, instance: &ZwpTextInputV3) {
        if let Some(focus) = self
            .focus()
            .filter(|focus| focus.is_alive() && focus.id().same_client_as(&instance.id()))
        {
            instance.enter(&focus);
        }
    }

    fn increment_serial(&self, text_input: &ZwpTextInputV3) {
        if let Some(instance) = self
            .inner
            .lock()
            .unwrap()
            .instances
            .get_mut(&text_input.id())
        {
            instance.serial += 1
        }
    }

    /// Tracked instances, and clients holding at least one of them.
    #[cfg(test)]
    pub(crate) fn instance_counts(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap();
        (inner.instances.len(), inner.instances_per_client.len())
    }

    /// Return the currently focused surface.
    pub fn focus(&self) -> Option<WlSurface> {
        self.inner.lock().unwrap().focus.clone()
    }

    /// SeedDesk patch: the active enabled field's committed cursor rectangle
    /// and exact owning surface, without requiring a running input method.
    /// Pending requests, disabled fields and ended focus return no geometry.
    /// A zero-width insertion line is valid; invalid client dimensions are
    /// unavailable rather than guessed or clamped onto the screen.
    pub fn active_cursor_rectangle(&self) -> Option<(WlSurface, Rectangle<i32, Logical>)> {
        let inner = self.inner.lock().unwrap();
        let surface = inner.focus.as_ref().filter(|surface| surface.is_alive())?;
        let active = inner.active_text_input_id.as_ref()?;
        inner.instances.get(active).filter(|instance| {
            instance.instance.is_alive() && instance.instance.id().same_client_as(&surface.id())
        })?;
        let rectangle = inner.cursor_rectangle?;
        Some((surface.clone(), rectangle))
    }

    /// SeedDesk patch: the active enabled field's committed content hint and
    /// purpose and its exact owning surface, without requiring a running input
    /// method. A field that never declared a content type, a disabled field
    /// and ended focus return nothing.
    pub fn active_content_type(&self) -> Option<(WlSurface, ContentHint, ContentPurpose)> {
        let inner = self.inner.lock().unwrap();
        let surface = inner.focus.as_ref().filter(|surface| surface.is_alive())?;
        let active = inner.active_text_input_id.as_ref()?;
        inner.instances.get(active).filter(|instance| {
            instance.instance.is_alive() && instance.instance.id().same_client_as(&surface.id())
        })?;
        let (hint, purpose) = inner.content_type?;
        Some((surface.clone(), hint, purpose))
    }

    /// Advance the focus for the client to `surface`.
    ///
    /// This doesn't send any 'enter' or 'leave' events.
    pub fn set_focus(&self, surface: Option<WlSurface>) {
        let mut inner = self.inner.lock().unwrap();
        if inner.focus != surface {
            inner.active_text_input_id = None;
            inner.cursor_rectangle = None;
            inner.content_type = None;
            for instance in inner.instances.values_mut() {
                instance.pending_state = TextInputState::default();
            }
        }
        inner.focus = surface;
    }

    /// Send `leave` on the text-input instance for the currently focused
    /// surface.
    pub fn leave(&self) {
        let mut inner = self.inner.lock().unwrap();
        // Leaving clears the active text input.
        inner.active_text_input_id = None;
        inner.cursor_rectangle = None;
        inner.content_type = None;
        for instance in inner.instances.values_mut() {
            instance.pending_state = TextInputState::default();
        }
        // NOTE: we implement it in a symmetrical way with `enter`.
        inner.with_focused_client_all_text_inputs(|text_input, focus, _| {
            text_input.leave(focus);
        });
    }

    /// Send `enter` on the text-input instance for the currently focused
    /// surface.
    pub fn enter(&self) {
        let mut inner = self.inner.lock().unwrap();
        // NOTE: protocol states that if we have multiple text inputs enabled, `enter` must
        // be send for each of them.
        inner.with_focused_client_all_text_inputs(|text_input, focus, _| {
            text_input.enter(focus);
        });
    }

    /// The `discard_state` is used when the input-method signaled that
    /// the state should be discarded and wrong serial sent.
    pub fn done(&self, discard_state: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.with_active_text_input(|text_input, _, serial| {
            if discard_state {
                debug!("discarding text-input state due to serial");
                // Discarding is done by sending non-matching serial.
                text_input.done(0);
            } else {
                text_input.done(serial);
            }
        });
    }

    /// SeedDesk patch: commit `text` to the focused client's active enabled
    /// field and end the batch with its current serial, exactly as an input
    /// method's commit reaches it, whether or not an input method runs.
    /// Answers whether such a field received it.
    pub fn commit_text(&self, text: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let mut sent = false;
        inner.with_active_text_input(|text_input, _, serial| {
            if text_input.is_alive() {
                text_input.commit_string(Some(text.to_owned()));
                text_input.done(serial);
                sent = true;
            }
        });
        sent
    }

    /// Access the text-input instance for the currently focused surface.
    pub fn with_focused_text_input<F>(&self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface),
    {
        let mut inner = self.inner.lock().unwrap();
        inner.with_focused_client_all_text_inputs(|ti, surface, _| {
            f(ti, surface);
        });
    }

    /// Access the active text-input instance for the currently focused surface.
    pub fn with_active_text_input<F>(&self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface),
    {
        let mut inner = self.inner.lock().unwrap();
        inner.with_active_text_input(|ti, surface, _| {
            f(ti, surface);
        });
    }

    /// Call the callback with the serial of the active text_input or with the passed
    /// `default` one when empty.
    pub(crate) fn active_text_input_serial_or_default<F>(&self, default: u32, mut callback: F)
    where
        F: FnMut(u32),
    {
        let mut inner = self.inner.lock().unwrap();
        let mut should_default = true;
        inner.with_active_text_input(|_, _, serial| {
            should_default = false;
            callback(serial);
        });
        if should_default {
            callback(default)
        }
    }
}

/// User data of ZwpTextInputV3 object
#[derive(Debug)]
pub struct TextInputUserData {
    pub(super) handle: TextInputHandle,
    pub(crate) input_method_handle: InputMethodHandle,
}

impl<D> Dispatch<ZwpTextInputV3, TextInputUserData, D> for TextInputManagerState
where
    D: Dispatch<ZwpTextInputV3, TextInputUserData>,
    D: SeatHandler,
    D: 'static,
{
    fn request(
        state: &mut D,
        _client: &wayland_server::Client,
        resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        data: &TextInputUserData,
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut wayland_server::DataInit<'_, D>,
    ) {
        // Always increment serial to not desync with clients.
        if matches!(request, zwp_text_input_v3::Request::Commit) {
            data.handle.increment_serial(resource);
        }

        let focus = match data.handle.focus() {
            Some(focus) if focus.id().same_client_as(&resource.id()) => focus,
            _ => {
                debug!("discarding text-input request for unfocused client");
                return;
            }
        };

        let mut guard = data.handle.inner.lock().unwrap();
        let pending_state = match guard
            .instances
            .get_mut(&resource.id())
            .map(|instance| &mut instance.pending_state)
        {
            Some(pending_state) => pending_state,
            None => {
                debug!("got request for untracked text-input");
                return;
            }
        };

        match request {
            zwp_text_input_v3::Request::Enable => {
                *pending_state = TextInputState::default();
                pending_state.enable = Some(true);
            }
            zwp_text_input_v3::Request::Disable => {
                pending_state.enable = Some(false);
            }
            zwp_text_input_v3::Request::SetSurroundingText { text, cursor, anchor } => {
                pending_state.surrounding_text = Some((text, cursor as u32, anchor as u32));
            }
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                pending_state.set_text_change_cause(cause);
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                pending_state.set_content_type(hint, purpose);
            }
            zwp_text_input_v3::Request::SetCursorRectangle { x, y, width, height } => {
                pending_state.cursor_rectangle = Some(Rectangle::new((x, y).into(), (width, height).into()));
            }
            zwp_text_input_v3::Request::Commit => {
                let mut new_state = mem::take(pending_state);
                let _ = pending_state;
                if guard.active_text_input_id.is_some() && guard.active_text_input_id != Some(resource.id()) {
                    debug!("discarding text_input request since we already have an active one");
                    return;
                }

                match new_state.enable {
                    Some(true) => {
                        guard.active_text_input_id = Some(resource.id());
                        // Enabling starts a fresh field lifetime. Never retain
                        // the previous field's rectangle if the new one omits it.
                        guard.cursor_rectangle = None;
                        guard.content_type = None;
                        // Drop the guard before calling to other subsystem.
                        drop(guard);
                        if data.input_method_handle.has_instance() {
                            data.input_method_handle.activate_input_method(state, &focus);
                        }
                    }
                    Some(false) => {
                        guard.active_text_input_id = None;
                        guard.cursor_rectangle = None;
                        guard.content_type = None;
                        // Drop the guard before calling to other subsystem.
                        drop(guard);
                        if data.input_method_handle.has_instance() {
                            data.input_method_handle.deactivate_input_method(state);
                        }
                        return;
                    }
                    None => {
                        if guard.active_text_input_id != Some(resource.id()) {
                            debug!("discarding text_input requests before enabling it");
                            return;
                        }

                        // Drop the guard before calling to other subsystems later on.
                        drop(guard);
                    }
                }

                if let Some(rectangle) = new_state.cursor_rectangle {
                    data.handle.inner.lock().unwrap().cursor_rectangle =
                        (rectangle.size.w >= 0 && rectangle.size.h > 0)
                            .then_some(rectangle);
                }
                if let Some(content_type) = new_state.content_type {
                    data.handle.inner.lock().unwrap().content_type = Some(content_type);
                }
                // Observing a field is independent of sending its text to an
                // input method. A suspended or absent engine receives nothing.
                if !data.input_method_handle.has_instance() {
                    return;
                }

                if let Some((text, cursor, anchor)) = new_state.surrounding_text.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.surrounding_text(text, cursor, anchor)
                    });
                }

                if let Some(cause) = new_state.text_change_cause.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.text_change_cause(cause);
                    });
                }

                if let Some((hint, purpose)) = new_state.content_type.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.content_type(hint, purpose);
                    });
                }

                if let Some(rect) = new_state.cursor_rectangle.take() {
                    data.input_method_handle
                        .set_text_input_rectangle::<D>(state, rect);
                }

                data.input_method_handle.with_instance(|input_method| {
                    input_method.done();
                });
            }
            zwp_text_input_v3::Request::Destroy => {
                // Nothing to do
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(state: &mut D, client: ClientId, text_input: &ZwpTextInputV3, data: &TextInputUserData) {
        let destroyed_id = text_input.id();
        let deactivate_im = {
            let mut inner = data.handle.inner.lock().unwrap();
            // A destructor run while its client disconnects is handed a
            // placeholder client id, so the count uses the one recorded at
            // creation.
            let client = match inner.instances.remove(&destroyed_id) {
                Some(removed) => {
                    if let Entry::Occupied(mut count) = inner.instances_per_client.entry(removed.client.clone())
                    {
                        *count.get_mut() -= 1;
                        if *count.get() == 0 {
                            count.remove();
                        }
                    }
                    removed.client
                }
                None => client,
            };
            let destroyed_active = inner.active_text_input_id.as_ref() == Some(&destroyed_id);
            if destroyed_active {
                inner.active_text_input_id = None;
                inner.cursor_rectangle = None;
                inner.content_type = None;
            }
            let destroyed_focused = inner
                .focus
                .as_ref()
                .map(|focus| focus.id().same_client_as(&destroyed_id))
                .unwrap_or(true);

            // Deactivate IM when we either lost focus entirely or destroyed text-input for the
            // currently focused client.
            destroyed_active || (destroyed_focused && !inner.instances_per_client.contains_key(&client))
        };

        if deactivate_im && data.input_method_handle.has_instance() {
            data.input_method_handle.deactivate_input_method(state);
        }
    }
}

#[derive(Debug)]
struct Instance {
    instance: ZwpTextInputV3,
    client: ClientId,
    serial: u32,
    pending_state: TextInputState,
}

#[derive(Debug, Default)]
struct TextInputState {
    enable: Option<bool>,
    surrounding_text: Option<(String, u32, u32)>,
    content_type: Option<(ContentHint, ContentPurpose)>,
    cursor_rectangle: Option<Rectangle<i32, Logical>>,
    text_change_cause: Option<ChangeCause>,
}

impl TextInputState {
    fn set_text_change_cause(&mut self, cause: wayland_server::WEnum<ChangeCause>) {
        if let Ok(cause) = cause.into_result() {
            self.text_change_cause = Some(cause);
        }
    }

    fn set_content_type(
        &mut self,
        hint: wayland_server::WEnum<ContentHint>,
        purpose: wayland_server::WEnum<ContentPurpose>,
    ) {
        // A content-type request changes both fields or neither. In particular,
        // an unknown purpose cannot downgrade a sensitive field's hint.
        if let (Ok(hint), Ok(purpose)) = (hint.into_result(), purpose.into_result()) {
            self.content_type = Some((hint, purpose));
        }
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use crate::wayland::test_support::{Fixture, State};
    #[test]
    fn committed_cursor_geometry_needs_no_engine_and_retires_with_its_field() {
        let mut f = Fixture::new();
        let surface = f.surface();
        let handle = TextInputHandle::default();
        let input = f.client.create_resource::<ZwpTextInputV3, _, State>(
            &f.handle(), 1,
            TextInputUserData { handle: handle.clone(), input_method_handle: InputMethodHandle::default() },
        ).unwrap();
        handle.add_instance(&input, f.client.id());
        handle.set_focus(Some(surface.clone()));
        handle.enter();
        let id = input.id().protocol_id();
        f.request(id, 1, &[]); // enable
        f.request(id, 6, &[40, 50, 0, 20]); // actual insertion line
        assert!(handle.active_cursor_rectangle().is_none(), "pending is not committed");
        f.request(id, 7, &[]);
        assert_eq!(handle.active_cursor_rectangle(), Some((surface.clone(), Rectangle::new((40, 50).into(), (0, 20).into()))));
        f.request(id, 6, &[400, 500, 2, 22]);
        assert_eq!(handle.active_cursor_rectangle().unwrap().1.loc, (40, 50).into());
        f.request(id, 7, &[]);
        assert_eq!(handle.active_cursor_rectangle().unwrap().1.loc, (400, 500).into());
        f.request(id, 1, &[]); // a fresh field without a rectangle
        f.request(id, 7, &[]);
        assert!(handle.active_cursor_rectangle().is_none());
        f.request(id, 6, &[30, 40, 2, 20]);
        f.request(id, 7, &[]);
        f.request(id, 2, &[]); // disable, still pending
        assert!(handle.active_cursor_rectangle().is_some());
        f.request(id, 7, &[]);
        assert!(handle.active_cursor_rectangle().is_none());
        f.request(id, 1, &[]);
        f.request(id, 6, &[30, 40, 2, 20]);
        f.request(id, 7, &[]);
        handle.leave();
        handle.set_focus(None);
        assert!(handle.active_cursor_rectangle().is_none());
        handle.set_focus(Some(surface));
        handle.enter();
        f.request(id, 7, &[]);
        assert!(handle.active_cursor_rectangle().is_none(), "an old field cannot survive focus loss");
    }

    #[test]
    fn committed_content_type_needs_no_engine_and_retires_with_its_field() {
        let mut f = Fixture::new();
        let surface = f.surface();
        let handle = TextInputHandle::default();
        let input = f.client.create_resource::<ZwpTextInputV3, _, State>(
            &f.handle(), 1,
            TextInputUserData { handle: handle.clone(), input_method_handle: InputMethodHandle::default() },
        ).unwrap();
        handle.add_instance(&input, f.client.id());
        handle.set_focus(Some(surface.clone()));
        handle.enter();
        let id = input.id().protocol_id();
        let password = |handle: &TextInputHandle| {
            handle
                .active_content_type()
                .map(|(field, hint, purpose)| (field == surface, hint, purpose))
        };
        f.request(id, 1, &[]); // enable
        f.request(id, 5, &[0x80, 8]); // sensitive data, password
        assert!(handle.active_content_type().is_none(), "pending is not committed");
        f.request(id, 7, &[]);
        assert_eq!(
            password(&handle),
            Some((true, ContentHint::SensitiveData, ContentPurpose::Password))
        );
        f.request(id, 4, &[0]); // a commit naming no content type keeps the field's
        f.request(id, 7, &[]);
        assert!(handle.active_content_type().is_some());
        f.request(id, 1, &[]); // a fresh field without a content type
        f.request(id, 7, &[]);
        assert!(handle.active_content_type().is_none(), "a new field starts undeclared");
        f.request(id, 5, &[0, 9]); // pin
        f.request(id, 7, &[]);
        assert_eq!(handle.active_content_type().unwrap().2, ContentPurpose::Pin);
        f.request(id, 2, &[]);
        f.request(id, 7, &[]);
        assert!(handle.active_content_type().is_none(), "a disabled field declares nothing");
        f.request(id, 1, &[]);
        f.request(id, 5, &[0x80, 8]);
        f.request(id, 7, &[]);
        handle.leave();
        handle.set_focus(None);
        assert!(handle.active_content_type().is_none());
        handle.set_focus(Some(surface.clone()));
        handle.enter();
        f.request(id, 7, &[]);
        assert!(handle.active_content_type().is_none(), "an old field cannot survive focus loss");
    }

    #[test]
    fn destroying_active_input_frees_the_slot_but_inactive_destruction_does_not() {
        use crate::input::SeatHandler;
        use crate::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
        use crate::wayland::input_method::InputMethodSeat;
        let mut f = Fixture::new();
        let surface = f.surface();
        let dh = f.handle();
        let mut seat = f.state.seat_state().new_wl_seat(&dh, "test");
        seat.add_keyboard(crate::input::keyboard::XkbConfig::default(), 200, 25)
            .unwrap();
        let wl_seat = f.bind_global::<crate::reexports::wayland_server::protocol::wl_seat::WlSeat>(7);
        crate::wayland::input_method::InputMethodManagerState::new::<State, _>(&dh, |_| true);
        let manager = f.bind_global::<ZwpInputMethodManagerV2>(1);
        let input_method = f.new_id();
        f.request(
            manager.id().protocol_id(),
            0,
            &[wl_seat.id().protocol_id(), input_method],
        );
        let im = seat.input_method().clone();
        assert!(im.has_instance());
        let handle = seat.user_data().get::<TextInputHandle>().unwrap().clone();
        let make = |f: &Fixture| {
            let ti = f
                .client
                .create_resource::<ZwpTextInputV3, _, State>(
                    &f.handle(),
                    1,
                    TextInputUserData {
                        handle: handle.clone(),
                        input_method_handle: im.clone(),
                    },
                )
                .unwrap();
            handle.add_instance(&ti, f.client.id());
            ti
        };
        let first = make(&f);
        let second = make(&f);
        let inactive = make(&f);
        handle.set_focus(Some(surface));
        handle.enter();
        f.request(first.id().protocol_id(), 1, &[]); // enable
        f.request(first.id().protocol_id(), 7, &[]); // commit
        assert_eq!(
            handle.inner.lock().unwrap().active_text_input_id,
            Some(first.id())
        );
        f.request(inactive.id().protocol_id(), 0, &[]); // destroy
        assert_eq!(
            handle.inner.lock().unwrap().active_text_input_id,
            Some(first.id())
        );
        f.request(first.id().protocol_id(), 0, &[]);
        assert_eq!(handle.inner.lock().unwrap().active_text_input_id, None);
        f.request(second.id().protocol_id(), 1, &[]);
        f.request(second.id().protocol_id(), 7, &[]);
        assert_eq!(
            handle.inner.lock().unwrap().active_text_input_id,
            Some(second.id())
        );
    }

    #[test]
    fn engines_arriving_and_leaving_refresh_the_focused_field_and_start_local_contexts_afresh() {
        use crate::input::SeatHandler;
        use crate::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
        use crate::wayland::input_method::{
            InputMethodManagerState, InputMethodSeat, LocalTextInput, LocalTextInputTarget,
        };
        let mut f = Fixture::new();
        let surface = f.surface();
        let dh = f.handle();
        let mut seat = f.state.seat_state().new_wl_seat(&dh, "test");
        seat.add_keyboard(crate::input::keyboard::XkbConfig::default(), 200, 25)
            .unwrap();
        let wl_seat = f
            .bind_global::<crate::reexports::wayland_server::protocol::wl_seat::WlSeat>(7)
            .id()
            .protocol_id();
        InputMethodManagerState::new::<State, _>(&dh, |_| true);
        let manager = f.bind_global::<ZwpInputMethodManagerV2>(1).id().protocol_id();
        seat.user_data().insert_if_missing(TextInputHandle::default);
        let im = seat.input_method().clone();
        let handle = seat.user_data().get::<TextInputHandle>().unwrap().clone();
        let ti = f
            .client
            .create_resource::<ZwpTextInputV3, _, State>(
                &dh,
                1,
                TextInputUserData {
                    handle: handle.clone(),
                    input_method_handle: im.clone(),
                },
            )
            .unwrap();
        handle.add_instance(&ti, f.client.id());
        let text_input = ti.id().protocol_id();
        let opcodes = |f: &mut Fixture, object: u32| {
            f.events()
                .into_iter()
                .filter(|event| event.object == object)
                .map(|event| event.opcode)
                .collect::<Vec<_>>()
        };
        const ENTER: u16 = 0;
        const LEAVE: u16 = 1;
        const ACTIVATE: u16 = 0;
        handle.set_focus(Some(surface.clone()));
        handle.enter();
        assert_eq!(opcodes(&mut f, text_input), [ENTER], "entered without an engine");

        // An arriving engine refreshes the entered field rather than
        // entering it a second time.
        let engine = f.new_id();
        f.request(manager, 0, &[wl_seat, engine]);
        assert_eq!(opcodes(&mut f, text_input), [LEAVE, ENTER]);
        // A leaving engine re-enters the field, which stays tracked without one.
        f.request(engine, 6, &[]);
        assert_eq!(opcodes(&mut f, text_input), [LEAVE, ENTER]);

        // A local field with an engine popup: the compositor's popup callback
        // may use the input-method handle.
        let engine = f.new_id();
        f.request(manager, 0, &[wl_seat, engine]);
        f.state.ime_probe = Some(im.clone());
        let popup_surface = f.surface();
        let popup = f.new_id();
        f.request(engine, 4, &[popup, popup_surface.id().protocol_id()]);
        let context = LocalTextInput {
            target: LocalTextInputTarget {
                identity: 1,
                revision: 1,
            },
            surrounding: None,
            purpose: ContentPurpose::Normal,
            rectangle: Rectangle::default(),
        };
        let popups = f.state.ime_popups;
        im.set_local_text_input(&mut f.state, &handle, Some(context.clone()));
        assert_eq!(f.state.ime_popups, popups + 1);
        assert!(opcodes(&mut f, engine).contains(&ACTIVATE));
        // An unfinished batch, then the engine leaves.
        let x = u32::from_ne_bytes([b'x', 0, 0, 0]);
        f.request(engine, 0, &[2, x]);
        f.request(engine, 6, &[]);
        assert!(f.state.local_updates.is_empty());

        // The next engine is activated for the same field and starts empty.
        let engine = f.new_id();
        f.request(manager, 0, &[wl_seat, engine]);
        f.events();
        im.set_local_text_input(&mut f.state, &handle, Some(context));
        assert!(opcodes(&mut f, engine).contains(&ACTIVATE));
        f.request(engine, 3, &[1]);
        assert_eq!(f.state.local_updates.len(), 1);
        assert_eq!(f.state.local_updates[0].commit, None);
        assert!(f
            .events()
            .iter()
            .all(|event| !(event.object == 1 && event.opcode == 0)));
    }

    #[test]
    fn unknown_enums_keep_the_previous_cause_and_complete_content_type() {
        use wayland_server::WEnum::{Unknown, Value};
        let mut state = TextInputState::default();
        state.set_text_change_cause(Value(ChangeCause::InputMethod));
        state.set_content_type(Value(ContentHint::SensitiveData), Value(ContentPurpose::Password));
        state.set_text_change_cause(Unknown(u32::MAX));
        assert_eq!(state.text_change_cause, Some(ChangeCause::InputMethod));
        for (hint, purpose) in [
            (Value(ContentHint::None), Unknown(u32::MAX)),
            (Unknown(u32::MAX), Value(ContentPurpose::Normal)),
            (Unknown(u32::MAX), Unknown(u32::MAX)),
        ] {
            state.set_content_type(hint, purpose);
            assert_eq!(
                state.content_type,
                Some((ContentHint::SensitiveData, ContentPurpose::Password))
            );
        }
        state.set_content_type(Value(ContentHint::None), Value(ContentPurpose::Normal));
        assert_eq!(
            state.content_type,
            Some((ContentHint::None, ContentPurpose::Normal))
        );
    }
    #[test]
    fn focus_broadcasts_to_all_instances_and_new_instance_enters_alone() {
        let mut f = Fixture::new();
        let surface = f.surface();
        let handle = TextInputHandle::default();
        let make = |f: &Fixture| {
            f.client
                .create_resource::<ZwpTextInputV3, _, State>(
                    &f.handle(),
                    1,
                    TextInputUserData {
                        handle: handle.clone(),
                        input_method_handle: InputMethodHandle::default(),
                    },
                )
                .unwrap()
        };
        let first = make(&f);
        let second = make(&f);
        handle.add_instance(&first, f.client.id());
        handle.add_instance(&second, f.client.id());
        handle.set_focus(Some(surface));
        handle.enter();
        let events = f.events();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.opcode == 0)
                .map(|e| e.object)
                .collect::<Vec<_>>(),
            vec![first.id().protocol_id(), second.id().protocol_id()]
        );
        let third = make(&f);
        handle.add_instance(&third, f.client.id());
        handle.enter_instance(&third);
        let events = f.events();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.opcode == 0)
                .map(|e| e.object)
                .collect::<Vec<_>>(),
            vec![third.id().protocol_id()]
        );
        handle.leave();
        let events = f.events();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.opcode == 1)
                .map(|e| e.object)
                .collect::<Vec<_>>(),
            vec![
                first.id().protocol_id(),
                second.id().protocol_id(),
                third.id().protocol_id()
            ]
        );
        let mut other = Fixture::new();
        let foreign = make(&other);
        handle.enter_instance(&foreign);
        assert!(f.events().is_empty());
        assert!(other.events().is_empty());
    }
}
