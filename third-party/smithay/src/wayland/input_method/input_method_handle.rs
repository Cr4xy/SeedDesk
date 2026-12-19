use std::{
    fmt,
    sync::{Arc, Mutex},
};

use tracing::warn;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{ChangeCause, ContentHint};
use wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
};
use wayland_server::{backend::ClientId, protocol::wl_surface::WlSurface};
use wayland_server::{
    protocol::wl_keyboard::KeymapFormat, Client, DataInit, Dispatch, DisplayHandle, Resource,
};

use crate::{
    input::{keyboard::KeyboardHandle, SeatHandler},
    utils::{alive_tracker::AliveTracker, Logical, Rectangle, SERIAL_COUNTER},
    wayland::{compositor, seat::WaylandFocus, text_input::TextInputHandle},
};

use super::{
    input_method_keyboard_grab::{InputMethodKeyboardGrab, InstalledGrab},
    input_method_popup_surface::{PopupHandle, PopupParent, PopupSurface},
    InputMethodHandler, InputMethodKeyboardUserData, InputMethodManagerState,
    InputMethodPopupSurfaceUserData, LocalTextInput, LocalTextInputUpdate, INPUT_POPUP_SURFACE_ROLE,
};

#[derive(Default, Debug)]
pub(crate) struct InputMethod {
    pub instance: Option<Instance>,
    pub popup_handle: PopupHandle,
    pub keyboard_grab: InputMethodKeyboardGrab,
    /// SeedDesk patch: while set, the connected input method is told about no
    /// text input, so it never activates and every key reaches the focused
    /// client directly. See [`InputMethodHandle::set_suspended`].
    pub suspended: bool,
    pub local: Option<LocalTextInput>,
    pub local_announced: bool,
    pub pending_local: LocalTextInputUpdate,
}

#[derive(Debug)]
pub(crate) struct Instance {
    pub object: ZwpInputMethodV2,
    pub serial: u32,
}

impl Instance {
    /// Send the done incrementing the serial.
    pub(crate) fn done(&mut self) {
        self.object.done();
        self.serial = self.serial.wrapping_add(1);
    }
}

/// Handle to an input method instance
#[derive(Default, Debug, Clone)]
pub struct InputMethodHandle {
    pub(crate) inner: Arc<Mutex<InputMethod>>,
}

impl InputMethodHandle {
    pub(super) fn add_instance(&self, instance: &ZwpInputMethodV2) {
        let mut inner = self.inner.lock().unwrap();
        // SeedDesk patch: the seat already has an input method, so the one
        // that just asked is the one told it is unavailable. Upstream told the
        // standing instance instead and never answered the new one.
        if inner.instance.is_some() {
            instance.unavailable();
        } else {
            inner.instance = Some(Instance {
                object: instance.clone(),
                serial: 0,
            });
        }
    }

    /// Whether there's an acitve instance of input-method.
    ///
    /// SeedDesk patch: a suspended input method counts as none, so text
    /// inputs are never routed to it; their geometry remains observable.
    pub(crate) fn has_instance(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.instance.is_some() && !inner.suspended && inner.local.is_none()
    }

    /// SeedDesk patch: the client holding this seat's input method, whether
    /// or not it is suspended.
    pub fn client(&self) -> Option<Client> {
        let inner = self.inner.lock().unwrap();
        inner
            .instance
            .as_ref()
            .and_then(|instance| instance.object.client())
    }

    /// SeedDesk patch: whether the input method is suspended.
    pub fn suspended(&self) -> bool {
        self.inner.lock().unwrap().suspended
    }

    /// SeedDesk patch: stop or resume handing text inputs to the connected
    /// input method, without disconnecting it.
    ///
    /// Suspending deactivates the input method — which dismisses its popup
    /// and lets an engine release its keyboard grab — and sends the focused
    /// client's text inputs a fresh `leave`/`enter` pair. A plain-layout
    /// field still supplies geometry; only an enabled engine receives text.
    /// Resuming refreshes that context so the field can activate it again. The state outlives
    /// any one instance: an input method connecting while suspended starts
    /// suspended.
    pub fn set_suspended<D: SeatHandler + 'static>(
        &self,
        state: &mut D,
        text_input: &TextInputHandle,
        suspended: bool,
    ) {
        let (connected, keyboard) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.suspended == suspended {
                return;
            }
            inner.suspended = suspended;
            inner.pending_local = LocalTextInputUpdate::default();
            inner.local_announced = false;
            let keyboard = inner
                .instance
                .as_ref()
                .and_then(|instance| instance.object.data::<InputMethodUserData<D>>())
                .map(|data| data.keyboard_handle.clone());
            (inner.instance.is_some(), keyboard)
        };
        if !connected {
            return;
        }
        if suspended {
            if let Some(keyboard) = keyboard {
                self.revoke_keyboard(state, &keyboard);
            }
            self.deactivate_input_method(state);
        }
        if !self.has_local_text_input() {
            // Re-publish the current context when the engine changes state,
            // while retaining text-input geometry in plain-layout mode too.
            text_input.leave();
            text_input.enter();
        }
    }

    // Retire only our installation, outside both ownership locks. An unrelated
    // compositor grab may have replaced it since the engine took the keyboard.
    fn revoke_keyboard<D: SeatHandler + 'static>(&self, state: &mut D, keyboard: &KeyboardHandle<D>) {
        let grab = self.inner.lock().unwrap().keyboard_grab.clone();
        let installed = grab.inner.lock().unwrap().grab.take();
        if let Some(installed) = installed {
            if keyboard.has_grab(installed.token) {
                keyboard.unset_grab(state);
            }
        }
    }

    fn admits(&self, object: &ZwpInputMethodV2) -> (bool, bool) {
        let inner = self.inner.lock().unwrap();
        (
            inner
                .instance
                .as_ref()
                .is_some_and(|instance| &instance.object == object),
            !inner.suspended,
        )
    }

    /// SeedDesk patch: move text-input focus to `surface` when it is not
    /// already there, exactly as a keyboard `enter` on that surface would.
    ///
    /// A compositor that delivers keyboard focus without Smithay's
    /// [`KeyboardTarget`](crate::input::keyboard::KeyboardTarget) `enter` on a
    /// `WlSurface` — because the client was never told it lost the keyboard —
    /// calls this so the input method follows the keyboard all the same.
    pub fn refocus_text_input<D: SeatHandler + 'static>(
        &self,
        state: &mut D,
        text_input: &TextInputHandle,
        surface: Option<WlSurface>,
    ) {
        if self.has_local_text_input() || text_input.focus() == surface {
            return;
        }
        let present = self.has_instance();
        if present {
            self.deactivate_input_method(state);
        }
        text_input.leave();
        text_input.set_focus(surface);
        text_input.enter();
    }

    /// SeedDesk patch: publish a validated compositor-owned context without a fake surface.
    pub fn set_local_text_input<D: SeatHandler + 'static>(
        &self,
        state: &mut D,
        text_input: &TextInputHandle,
        context: Option<LocalTextInput>,
    ) {
        let (changed, replacing, keyboard) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.local != context
                    || (context.is_some() && !inner.local_announced && inner.instance.is_some()),
                inner.local.as_ref().map(|c| c.target.identity)
                    != context.as_ref().map(|c| c.target.identity),
                inner
                    .instance
                    .as_ref()
                    .and_then(|i| i.object.data::<InputMethodUserData<D>>())
                    .map(|d| d.keyboard_handle.clone()),
            )
        };
        if !changed {
            return;
        }
        if replacing {
            if let Some(keyboard) = keyboard {
                self.revoke_keyboard(state, &keyboard);
            }
            self.deactivate_input_method(state);
            text_input.leave();
            text_input.set_focus(None);
        }
        let mut inner = self.inner.lock().unwrap();
        let edit_changed = inner
            .local
            .as_ref()
            .map(|old| (old.target, &old.surrounding, old.purpose))
            != context
                .as_ref()
                .map(|new| (new.target, &new.surrounding, new.purpose));
        inner.local = context;
        if edit_changed {
            inner.pending_local = LocalTextInputUpdate::default();
        }
        let Some(context) = inner.local.clone().filter(|_| !inner.suspended) else {
            inner.local_announced = false;
            return;
        };
        let activate = replacing || !inner.local_announced;
        let Some(instance) = inner.instance.as_mut() else {
            return;
        };
        if activate || edit_changed {
            if activate {
                instance.object.activate();
            }
            let (text, cursor, anchor) = context.surrounding.clone().unwrap_or_default();
            instance.object.surrounding_text(text, cursor, anchor);
            instance.object.content_type(ContentHint::None, context.purpose);
            instance.object.text_change_cause(ChangeCause::Other);
            instance.done();
            inner.local_announced = true;
        }
        // Moving a popup anchor is not a new edit context: preserve the done
        // serial and any partial batch the engine is still constructing.
        inner.popup_handle.rectangle = context.rectangle;
        if let Some(mut popup) = inner.popup_handle.surface.clone() {
            popup.set_parent(None);
            popup.local_target = Some(context.target.identity);
            popup.set_text_input_rectangle(
                context.rectangle.loc.x,
                context.rectangle.loc.y,
                context.rectangle.size.w,
                context.rectangle.size.h,
            );
            inner.popup_handle.surface = Some(popup.clone());
            let new_popup = inner
                .instance
                .as_ref()
                .map(|instance| instance.object.data::<InputMethodUserData<D>>().unwrap().new_popup);
            // The compositor's callback may use this handle: never call it locked.
            drop(inner);
            if let Some(new_popup) = new_popup {
                new_popup(state, popup);
            }
        }
    }

    /// Whether a compositor-local target owns this seat's text input.
    pub fn has_local_text_input(&self) -> bool {
        self.inner.lock().unwrap().local.is_some()
    }

    /// Callback function to access the input method object
    pub(crate) fn with_instance<F>(&self, f: F)
    where
        F: FnOnce(&mut Instance),
    {
        let mut inner = self.inner.lock().unwrap();
        if let Some(instance) = inner.instance.as_mut() {
            f(instance);
        }
    }

    /// Callback function to access the input method.
    pub(crate) fn with_input_method<F>(&self, mut f: F)
    where
        F: FnMut(&mut InputMethod),
    {
        let mut inner = self.inner.lock().unwrap();
        f(&mut inner);
    }

    /// Indicates that an input method has grabbed a keyboard
    pub fn keyboard_grabbed(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        let keyboard = inner.keyboard_grab.inner.lock().unwrap();
        keyboard.grab.is_some()
    }

    /// SeedDesk patch: whether our exact installation still holds this keyboard.
    pub fn owns_keyboard_grab<D: SeatHandler + 'static>(&self, keyboard: &KeyboardHandle<D>) -> bool {
        let grab = self.inner.lock().unwrap().keyboard_grab.clone();
        let token = grab
            .inner
            .lock()
            .unwrap()
            .grab
            .as_ref()
            .map(|installed| installed.token);
        token.is_some_and(|token| keyboard.has_grab(token))
    }

    pub(crate) fn set_text_input_rectangle<D: SeatHandler + 'static>(
        &self,
        state: &mut D,
        rect: Rectangle<i32, Logical>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner.popup_handle.rectangle = rect;

        let mut popup_surface = match inner.popup_handle.surface.clone() {
            Some(popup_surface) => popup_surface,
            None => return,
        };

        popup_surface.set_text_input_rectangle(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);

        if let Some(instance) = &inner.instance {
            let data = instance.object.data::<InputMethodUserData<D>>().unwrap();
            (data.popup_repositioned)(state, popup_surface);
        };
    }

    /// Activate input method on the given surface.
    pub(crate) fn activate_input_method<D: SeatHandler + 'static>(&self, state: &mut D, surface: &WlSurface) {
        self.with_input_method(|im| {
            if let Some(instance) = im.instance.as_ref() {
                instance.object.activate();
                if let Some(popup) = im.popup_handle.surface.as_mut() {
                    let data = instance.object.data::<InputMethodUserData<D>>().unwrap();
                    let location = (data.popup_geometry_callback)(state, surface);
                    // Remove old popup.
                    (data.dismiss_popup)(state, popup.clone());

                    // Add a new one with updated parent.
                    let parent = PopupParent {
                        surface: surface.clone(),
                        location,
                    };
                    popup.set_parent(Some(parent));
                    (data.new_popup)(state, popup.clone());
                }
            }
        });
    }

    /// Deactivate the active input method.
    ///
    /// The `done` is always send when deactivating IME.
    pub(crate) fn deactivate_input_method<D: SeatHandler + 'static>(&self, state: &mut D) {
        self.with_input_method(|im| {
            if let Some(instance) = im.instance.as_mut() {
                instance.object.deactivate();
                instance.done();
                im.pending_local = LocalTextInputUpdate::default();
                im.local_announced = false;
                if let Some(popup) = im.popup_handle.surface.as_mut() {
                    let data = instance.object.data::<InputMethodUserData<D>>().unwrap();
                    if popup.get_parent().is_some() || popup.local_target.is_some() {
                        (data.dismiss_popup)(state, popup.clone());
                    }
                    popup.set_parent(None);
                    popup.local_target = None;
                }
            }
        });
    }
}

/// User data of ZwpInputMethodV2 object
pub struct InputMethodUserData<D: SeatHandler> {
    pub(crate) admitted: bool,
    pub(crate) filter: Arc<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
    pub(super) handle: InputMethodHandle,
    pub(crate) text_input_handle: TextInputHandle,
    pub(crate) keyboard_handle: KeyboardHandle<D>,
    pub(crate) popup_geometry_callback: fn(&D, &WlSurface) -> Rectangle<i32, Logical>,
    pub(crate) new_popup: fn(&mut D, PopupSurface),
    pub(crate) popup_repositioned: fn(&mut D, PopupSurface),
    pub(crate) dismiss_popup: fn(&mut D, PopupSurface),
}

impl<D: SeatHandler> fmt::Debug for InputMethodUserData<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputMethodUserData")
            .field("handle", &self.handle)
            .field("text_input_handle", &self.text_input_handle)
            .field("keyboard_handle", &self.keyboard_handle)
            .finish()
    }
}

impl<D> Dispatch<ZwpInputMethodV2, InputMethodUserData<D>, D> for InputMethodManagerState
where
    D: Dispatch<ZwpInputMethodV2, InputMethodUserData<D>>,
    D: Dispatch<ZwpInputPopupSurfaceV2, InputMethodPopupSurfaceUserData>,
    D: Dispatch<ZwpInputMethodKeyboardGrabV2, InputMethodKeyboardUserData<D>>,
    D: SeatHandler,
    D: InputMethodHandler,
    <D as SeatHandler>::KeyboardFocus: WaylandFocus,
    D: 'static,
{
    fn request(
        state: &mut D,
        client: &Client,
        seat: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        data: &InputMethodUserData<D>,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let (owner, enabled) = data.handle.admits(seat);
        let owner = owner && data.admitted && (data.filter)(client);
        if matches!(
            request,
            zwp_input_method_v2::Request::CommitString { .. }
                | zwp_input_method_v2::Request::SetPreeditString { .. }
                | zwp_input_method_v2::Request::DeleteSurroundingText { .. }
                | zwp_input_method_v2::Request::Commit { .. }
        ) && (!owner || !enabled)
        {
            return;
        }
        if owner && enabled && data.handle.has_local_text_input() {
            let mut inner = data.handle.inner.lock().unwrap();
            let target = inner.local.as_ref().unwrap().target;
            match &request {
                zwp_input_method_v2::Request::CommitString { text } => {
                    inner.pending_local.commit = Some(text.clone());
                    return;
                }
                zwp_input_method_v2::Request::SetPreeditString {
                    text,
                    cursor_begin,
                    cursor_end,
                } => {
                    inner.pending_local.preedit = Some((text.clone(), *cursor_begin, *cursor_end));
                    return;
                }
                zwp_input_method_v2::Request::DeleteSurroundingText {
                    before_length,
                    after_length,
                } => {
                    inner.pending_local.before = *before_length;
                    inner.pending_local.after = *after_length;
                    return;
                }
                zwp_input_method_v2::Request::Commit { serial } => {
                    let update = std::mem::take(&mut inner.pending_local);
                    let valid = inner.instance.as_ref().is_some_and(|i| i.serial == *serial)
                        && inner.local_announced;
                    drop(inner);
                    if valid {
                        state.local_text_input(target, *serial, update);
                    }
                    return;
                }
                _ => {}
            }
        }
        match request {
            zwp_input_method_v2::Request::CommitString { text } => {
                data.text_input_handle.with_active_text_input(|ti, _surface| {
                    ti.commit_string(Some(text.clone()));
                });
            }
            zwp_input_method_v2::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                data.text_input_handle.with_active_text_input(|ti, _surface| {
                    ti.preedit_string(Some(text.clone()), cursor_begin, cursor_end);
                });
            }
            zwp_input_method_v2::Request::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                data.text_input_handle.with_active_text_input(|ti, _surface| {
                    ti.delete_surrounding_text(before_length, after_length);
                });
            }
            zwp_input_method_v2::Request::Commit { serial } => {
                let current_serial = data
                    .handle
                    .inner
                    .lock()
                    .unwrap()
                    .instance
                    .as_ref()
                    .map(|i| i.serial)
                    .unwrap_or(0);

                data.text_input_handle.done(serial != current_serial);
            }
            zwp_input_method_v2::Request::GetInputPopupSurface { id, surface } => {
                if !owner {
                    data_init.init(
                        id,
                        InputMethodPopupSurfaceUserData {
                            alive_tracker: AliveTracker::default(),
                        },
                    );
                    return;
                }
                if compositor::give_role(&surface, INPUT_POPUP_SURFACE_ROLE).is_err()
                    && compositor::get_role(&surface) != Some(INPUT_POPUP_SURFACE_ROLE)
                {
                    // Protocol requires this raise an error, but doesn't define an error enum
                    seat.post_error(0u32, "Surface already has a role.");
                    return;
                }

                let parent = match data.text_input_handle.focus().filter(|_| enabled) {
                    Some(parent) => {
                        let location = state.parent_geometry(&parent);
                        Some(PopupParent {
                            surface: parent,
                            location,
                        })
                    }
                    None => None,
                };
                let mut input_method = data.handle.inner.lock().unwrap();

                let instance = data_init.init(
                    id,
                    InputMethodPopupSurfaceUserData {
                        alive_tracker: AliveTracker::default(),
                    },
                );
                let popup_rect = Arc::new(Mutex::new(input_method.popup_handle.rectangle));
                let mut popup = PopupSurface::new(instance, surface, popup_rect, parent);
                popup.local_target = input_method
                    .local
                    .as_ref()
                    .filter(|_| enabled)
                    .map(|c| c.target.identity);
                input_method.popup_handle.surface = Some(popup.clone());
                drop(input_method);
                if popup.get_parent().is_some() || popup.local_target.is_some() {
                    state.new_popup(popup);
                }
            }
            zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                let token = (owner && enabled).then(|| SERIAL_COUNTER.next_serial());
                let grab = data.handle.inner.lock().unwrap().keyboard_grab.clone();
                let instance = data_init.init(
                    keyboard,
                    InputMethodKeyboardUserData {
                        handle: grab.clone(),
                        keyboard_handle: data.keyboard_handle.clone(),
                        token,
                    },
                );
                let Some(token) = token else {
                    return;
                };
                // Recheck at mutation; callbacks below run with ownership locks dropped.
                let input_method = data.handle.inner.lock().unwrap();
                if input_method.suspended
                    || input_method
                        .instance
                        .as_ref()
                        .is_none_or(|instance| &instance.object != seat)
                {
                    return;
                }
                {
                    let mut keyboard = grab.inner.lock().unwrap();
                    keyboard.grab = Some(InstalledGrab {
                        object: instance.clone(),
                        token,
                    });
                    keyboard.text_input_handle = data.text_input_handle.clone();
                }
                drop(input_method);
                state.keyboard_grab_requested(&data.keyboard_handle);
                data.keyboard_handle.set_grab(state, grab, token);
                let guard = data.keyboard_handle.arc.internal.lock().unwrap();
                instance.repeat_info(guard.repeat_rate, guard.repeat_delay);
                let keymap_file = data.keyboard_handle.arc.keymap.lock().unwrap();
                let res = keymap_file.with_fd(false, |fd, size| {
                    instance.keymap(KeymapFormat::XkbV1, fd, size as u32);
                });

                if let Err(err) = res {
                    warn!(err = ?err, "Failed to send keymap to client");
                } else {
                    // Modifiers can be latched when taking the grab, thus we must send them to keep
                    // them in sync.
                    let mods = guard.mods_state.serialized;
                    instance.modifiers(
                        SERIAL_COUNTER.next_serial().into(),
                        mods.depressed,
                        mods.latched,
                        mods.locked,
                        mods.layout_effective,
                    );
                }
            }
            zwp_input_method_v2::Request::Destroy => {
                // Nothing to do
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut D,
        _client: ClientId,
        input_method: &ZwpInputMethodV2,
        data: &InputMethodUserData<D>,
    ) {
        // SeedDesk patch: only the seat's own instance ends the seat's input
        // method; an instance that was told it is unavailable never held it.
        // A suspended one never entered any text input, so none is left.
        let suspended = {
            let mut inner = data.handle.inner.lock().unwrap();
            if inner
                .instance
                .as_ref()
                .is_none_or(|instance| &instance.object != input_method)
            {
                return;
            }
            inner.instance = None;
            // A later engine starts its own local context from the beginning.
            inner.local_announced = false;
            inner.pending_local = LocalTextInputUpdate::default();
            inner.suspended
        };
        data.handle.revoke_keyboard(state, &data.keyboard_handle);
        let popup = data.handle.inner.lock().unwrap().popup_handle.surface.take();
        if let Some(popup) = popup {
            state.dismiss_popup(popup);
        }
        state.input_method_destroyed();
        if !suspended && !data.handle.has_local_text_input() {
            // Re-publish the focused field without the engine, as suspension
            // does: its geometry and content type are tracked without one.
            data.text_input_handle.leave();
            data.text_input_handle.enter();
        }
    }
}
