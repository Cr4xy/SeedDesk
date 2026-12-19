//! The seat's input method.
//!
//! Every client may ask for `zwp_text_input_v3`: it is how a text field says
//! where it is and takes composed text, and it grants nothing. The other half
//! — `zwp_input_method_v2`, which reads every key typed into a field and
//! writes text into it, and `zwp_virtual_keyboard_v1`, which an engine uses to
//! hand back the keys it did not want — is the whole keyboard, so only the
//! connections of the one registry application the generation named as the
//! input method ever see those globals. Which program that is, and whether
//! fields go to it now, is [`InputMethodPolicy`], stated by the generation.
//!
//! The engine draws its own candidate list into an input popup surface. That
//! surface is drawn as an overlay of the window being typed into, like a menu
//! of that window, so it is damaged, captured and withheld with it. Where it
//! stands follows the same rule a menu's positioner gives: below the text
//! cursor, above it where the display has no room below, and slid back inside
//! the display sideways — the protocol leaves placement to the compositor,
//! and keeping a popup on its window's display is what the broker already
//! does for every other popup.
//!
//! An X11 program's fields reach the engine through its X server's bridge,
//! which is that server's X input method and states the focused field as a
//! text field of its own. So while the keyboard is on one of a server's
//! windows, the text-input focus is on that bridge's surface instead. The
//! bridge states its text cursor in desktop coordinates, as it does drag
//! positions, and the candidate list it is given is drawn over the X11
//! window being typed into.

use super::*;
use crate::desktop_protocol::{validate_desktop_text_input, DesktopTextInput, InputMethodPolicy};
use seeddesk_ui::composition::{Preedit, Purpose, Target, Transaction, Update};
use smithay::wayland::{
    compositor::SubsurfaceCachedState,
    input_method::{
        InputMethodHandler, InputMethodManagerState, InputMethodSeat, LocalTextInput,
        LocalTextInputTarget, LocalTextInputUpdate, PopupSurface as InputMethodPopup,
        INPUT_POPUP_SURFACE_ROLE,
    },
    text_input::{TextInputManagerState, TextInputSeat},
    virtual_keyboard::VirtualKeyboardManagerState,
};
use std::sync::RwLock;

smithay::delegate_text_input_manager!(WaylandState);
smithay::delegate_input_method_manager!(WaylandState);
smithay::delegate_virtual_keyboard_manager!(WaylandState);

/// Arc<RwLock> needed because libwayland global filters run outside WaylandState borrows.
#[derive(Clone, Default)]
pub(super) struct InputMethodAuthority(Arc<RwLock<Option<String>>>);

impl InputMethodAuthority {
    pub(super) fn admits(&self, client: &Client) -> bool {
        let named = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(named) = named.as_deref() else {
            return false;
        };
        client
            .get_data::<ClientState>()
            .and_then(|state| state.application.as_ref())
            .is_some_and(|application| application.application_id == named)
    }

    fn name(&self, application_id: Option<String>) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = application_id;
    }
}

/// The globals of the seat's input method, kept alive for the session.
pub(super) struct InputMethodGlobals {
    _text_input: TextInputManagerState,
    _input_method: InputMethodManagerState,
    _virtual_keyboard: VirtualKeyboardManagerState,
    pub(super) authority: InputMethodAuthority,
    pub(super) local: Option<DesktopTextInput>,
    pub(super) popup: Option<InputMethodPopup>,
    pub(super) popup_buttons: Vec<u32>,
    pub(super) routed_keys: BTreeSet<Keycode>,
    pub(super) suspended: bool,
    /// Whether the engine delivered a batch into the local field since the
    /// field was last reset. Only then is there a composition to withdraw,
    /// so an engine that comes and goes without typing causes no reset.
    composed: bool,
    next_transaction: u64,
    pub(super) pending_transaction: Option<(u64, Target)>,
}

impl InputMethodGlobals {
    pub(super) fn new(display_handle: &DisplayHandle) -> Self {
        let authority = InputMethodAuthority::default();
        let input_method = {
            let authority = authority.clone();
            InputMethodManagerState::new::<WaylandState, _>(display_handle, move |client| {
                authority.admits(client)
            })
        };
        let virtual_keyboard = {
            let authority = authority.clone();
            VirtualKeyboardManagerState::new::<WaylandState, _>(display_handle, move |client| {
                authority.admits(client)
            })
        };
        Self {
            _text_input: TextInputManagerState::new::<WaylandState>(display_handle),
            _input_method: input_method,
            _virtual_keyboard: virtual_keyboard,
            authority,
            local: None,
            popup: None,
            popup_buttons: Vec::new(),
            routed_keys: BTreeSet::new(),
            suspended: true,
            composed: false,
            next_transaction: 0,
            pending_transaction: None,
        }
    }
}

impl WaylandState {
    /// Naming the app exposes the input-method globals; enabling it lets text fields reach it.
    /// Disabled engines stay connected with no field updates so re-enabling avoids a restart while
    /// typing bypasses them.
    pub(super) fn configure_input_method(&mut self, policy: InputMethodPolicy) {
        self.input_method
            .authority
            .name(policy.application_id.clone());
        info!(
            event = "input_method_configured",
            named = policy.application_id.is_some(),
            enabled = policy.enabled
        );
        self.desktop_keyboard.input_method.policy = policy;
        self.refresh_input_method();
    }

    /// Syncs suspension and keyboard facts with the active declaration and connection, returning
    /// whether they changed.
    /// An unnamed engine is always suspended even if enabled, so globals bound under an earlier
    /// declaration cannot keep reading keyboard input.
    pub(super) fn refresh_input_method(&mut self) -> bool {
        let handle = self.seat.input_method().clone();
        let text_input = self.seat.text_input().clone();
        let client = handle.client();
        let connected = client
            .as_ref()
            .is_some_and(|client| self.input_method.authority.admits(client));
        let suspended = self.desktop_appearance.lock_screen
            || !self.desktop_keyboard.input_method.policy.enabled
            || !connected;
        if suspended && !self.input_method.suspended {
            self.reset_local_composition();
        }
        self.input_method.suspended = suspended;
        handle.set_suspended(self, &text_input, suspended);
        self.publish_local_text_input();
        let grabbed = !suspended && handle.owns_keyboard_grab(&self.keyboard);
        let changed = self.desktop_keyboard.input_method.connected != connected
            || self.desktop_keyboard.input_method.grabbed != grabbed;
        self.desktop_keyboard.input_method.grabbed = grabbed;
        if changed {
            info!(event = "input_method_connection_changed", connected);
            self.desktop_keyboard.input_method.connected = connected;
        }
        changed
    }

    /// Adopt only a validated generic target. No application identity is synthesized.
    pub(super) fn set_local_text_input(&mut self, context: Option<DesktopTextInput>) {
        if context
            .as_ref()
            .is_some_and(|c| validate_desktop_text_input(c, &self.desktop_outputs).is_err())
        {
            warn!(event = "local_text_input_refused");
            return;
        }
        if self.desktop_appearance.lock_screen && context.is_some() {
            return;
        }
        if self
            .input_method
            .local
            .as_ref()
            .zip(context.as_ref())
            .is_some_and(|(old, new)| {
                let old_context = &old.context;
                let new_context = &new.context;
                let edit_changed = old_context.surrounding != new_context.surrounding
                    || old_context.purpose != new_context.purpose
                    || old_context.sensitive != new_context.sensitive;
                old_context.target.identity == new_context.target.identity
                    && (new_context.target.revision < old_context.target.revision
                        || (new_context.target.revision == old_context.target.revision
                            && edit_changed))
            })
        {
            warn!(event = "local_text_input_revision_refused");
            return;
        }
        if self.input_method.local == context {
            return;
        }
        if self.input_method.local.as_ref().map(|c| c.context.target)
            != context.as_ref().map(|c| c.context.target)
        {
            self.input_method.pending_transaction = None;
        }
        self.input_method.local = context;
        self.publish_local_text_input();
        if self.input_method.local.is_none() {
            let focus = self
                .keyboard
                .current_focus()
                .map(|target| target.surface().clone());
            self.follow_keyboard_with_text_input(focus.as_ref());
        }
        self.redraw_requested.everything();
    }

    /// Withdraws the engine's composition from the local field; charged to the broker (not any app)
    /// so it still reaches the desktop after engine disconnect.
    /// Only emitted after at least one engine-delivered batch.
    fn reset_local_composition(&mut self) {
        let pending = self.input_method.pending_transaction.take();
        let composed = std::mem::take(&mut self.input_method.composed);
        if let Some(context) = self.input_method.local.as_ref().filter(|_| composed) {
            self.pending_client_events
                .push(DesktopEvent::TextInputReset {
                    target: context.context.target,
                    after_transaction: pending
                        .filter(|(_, target)| *target == context.context.target)
                        .map(|(sequence, _)| sequence),
                });
        }
        self.input_method.popup = None;
        self.redraw_requested.everything();
    }

    fn publish_local_text_input(&mut self) {
        use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ContentPurpose;
        let context = self
            .input_method
            .local
            .as_ref()
            .filter(|_| !self.desktop_appearance.lock_screen)
            .filter(|c| validate_desktop_text_input(c, &self.desktop_outputs).is_ok())
            .map(|c| {
                let rectangle = c.context.cursor_rectangle;
                let output = self.desktop_outputs[c.output];
                LocalTextInput {
                    target: LocalTextInputTarget {
                        identity: c.context.target.identity,
                        revision: c.context.target.revision,
                    },
                    surrounding: c
                        .context
                        .surrounding
                        .as_ref()
                        .map(|s| (s.text.clone(), s.cursor, s.anchor)),
                    purpose: match c.context.purpose {
                        Purpose::Search => ContentPurpose::Normal,
                        Purpose::Email => ContentPurpose::Email,
                        Purpose::Url => ContentPurpose::Url,
                        Purpose::Number => ContentPurpose::Number,
                        _ => ContentPurpose::Normal,
                    },
                    rectangle: SmithayRectangle::new(
                        (output.x + rectangle.x, output.y + rectangle.y).into(),
                        (rectangle.width, rectangle.height).into(),
                    ),
                }
            });
        let handle = self.seat.input_method().clone();
        let text_input = self.seat.text_input().clone();
        handle.set_local_text_input(self, &text_input, context);
    }

    pub(super) fn local_input_popup(&self) -> Option<InlaySnapshot> {
        if self.input_method.suspended || self.desktop_appearance.lock_screen {
            return None;
        }
        let popup = self.input_method.popup.as_ref().filter(|p| p.alive())?;
        let context = self.input_method.local.as_ref()?;
        if popup.local_target() != Some(context.context.target.identity) {
            return None;
        }
        let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
        let location = popup.location();
        let output = self.desktop_outputs.get(context.output)?;
        Some(InlaySnapshot {
            surface: popup.wl_surface().clone(),
            rectangle: Rect {
                x: location.x,
                y: location.y,
                width: size.w.min(output.right().saturating_sub(location.x)).max(0),
                height: size
                    .h
                    .min(output.bottom().saturating_sub(location.y))
                    .max(0),
            },
            callback_output: self.desktop_output_globals.get(context.output).cloned(),
            level: None,
        })
    }

    pub(super) fn local_input_popup_at(
        &self,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        let popup = self.local_input_popup()?;
        if !popup.rectangle.contains(point) {
            return None;
        }
        under_from_surface_tree(
            &popup.surface,
            (
                point.x - f64::from(popup.rectangle.x),
                point.y - f64::from(popup.rectangle.y),
            )
                .into(),
            (0, 0),
            WindowSurfaceType::ALL,
        )
        .map(|(surface, offset)| {
            (
                surface,
                (offset + SmithayPoint::from((popup.rectangle.x, popup.rectangle.y))).to_f64(),
            )
        })
    }

    /// Smithay only updates text-input focus on keyboard enter, missing windows with retained
    /// focus.
    pub(super) fn follow_keyboard_with_text_input(&mut self, focused: Option<&WlSurface>) {
        let focused = focused.map(|surface| {
            self.x_text_input_bridge(surface)
                .unwrap_or_else(|| surface.clone())
        });
        let handle = self.seat.input_method().clone();
        let text_input = self.seat.text_input().clone();
        handle.refocus_text_input(self, &text_input, focused);
    }

    /// The surface of the bridge that types into the X server `surface`
    /// belongs to, when it is an X11 window's and its bridge is running.
    pub(super) fn x_text_input_bridge(&self, surface: &WlSurface) -> Option<WlSurface> {
        let client = self.display_handle.get_client(surface.id()).ok()?;
        self.xwayland
            .iter()
            .find(|instance| instance.client.id() == client.id())?
            .drag_bridge
            .as_ref()?
            .surface
            .clone()
            .filter(WlSurface::is_alive)
    }

    fn is_x_text_input_bridge(&self, surface: &WlSurface) -> bool {
        self.xwayland.iter().any(|instance| {
            instance
                .drag_bridge
                .as_ref()
                .and_then(|bridge| bridge.surface.as_ref())
                == Some(surface)
        })
    }

    /// The candidate lists an X11 window shows while it is typed into, as
    /// offsets from `origin`, the window's own: the keyboard is on the
    /// window, and the popups are its server's bridge's.
    pub(super) fn x_input_method_popups(
        &self,
        window_surface: &WlSurface,
        origin: SmithayPoint<i32, Logical>,
    ) -> Vec<(WlSurface, SmithayPoint<i32, Logical>)> {
        if self.input_method.suspended
            || self.desktop_appearance.lock_screen
            || self
                .keyboard
                .current_focus()
                .is_none_or(|focus| focus.surface() != window_surface)
        {
            return Vec::new();
        }
        let Some(bridge) = self.x_text_input_bridge(window_surface) else {
            return Vec::new();
        };
        PopupManager::popups_for_surface(&bridge)
            .map(|(popup, location)| {
                (
                    popup.wl_surface().clone(),
                    location - popup.geometry().loc - origin,
                )
            })
            .collect()
    }

    /// Never touch the seat's input-method handle here; Smithay holds its lock during handler
    /// callbacks.
    fn place_input_method_popup(&mut self, popup: &InputMethodPopup) {
        if let Some(identity) = popup.local_target() {
            if self.input_method.suspended || self.desktop_appearance.lock_screen {
                return;
            }
            let Some(context) = self
                .input_method
                .local
                .as_ref()
                .filter(|c| c.context.target.identity == identity)
            else {
                return;
            };
            let Some(output) = self.desktop_outputs.get(context.output).copied() else {
                return;
            };
            let cursor = context.context.cursor_rectangle;
            let cursor = Rect {
                x: output.x + cursor.x,
                y: output.y + cursor.y,
                width: cursor.width,
                height: cursor.height,
            };
            let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
            let (x, y) = input_popup_position(cursor, (size.w, size.h), Some(output));
            popup.set_location((x, y).into());
            popup.surface_role.text_input_rectangle(
                cursor.x - x,
                cursor.y - y,
                cursor.width,
                cursor.height,
            );
            return;
        }
        let Some(parent) = popup.get_parent() else {
            return;
        };
        if self.is_x_text_input_bridge(&parent.surface) {
            // The bridge's surface stands at the desktop's origin, so its
            // text cursor already is a desktop position, on whichever display
            // holds it.
            let cursor = popup.text_input_rectangle();
            let cursor = Rect {
                x: cursor.loc.x,
                y: cursor.loc.y,
                width: cursor.size.w.max(0),
                height: cursor.size.h.max(0),
            };
            let output = self.desktop_outputs.iter().copied().find(|output| {
                output.contains(crate::model::Point {
                    x: f64::from(cursor.x),
                    y: f64::from(cursor.y),
                })
            });
            let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
            let (x, y) = input_popup_position(cursor, (size.w, size.h), output);
            popup.set_location((x, y).into());
            popup.surface_role.text_input_rectangle(
                cursor.x - x,
                cursor.y - y,
                cursor.width,
                cursor.height,
            );
            return;
        }
        let root = root_surface(&parent.surface);
        let Some(window) = self
            .windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&root))
        else {
            return;
        };
        let origin = window.surface_origin();
        let output = popup_constraint_output(window.rectangle, &self.desktop_outputs);
        let parent_offset = subsurface_offset(&parent.surface);
        let cursor = popup.text_input_rectangle();
        let cursor = Rect {
            x: origin.x + parent_offset.x + cursor.loc.x,
            y: origin.y + parent_offset.y + cursor.loc.y,
            width: cursor.size.w.max(0),
            height: cursor.size.h.max(0),
        };
        let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
        let (x, y) = input_popup_position(cursor, (size.w, size.h), output);
        // Subtract window geometry offset because window_popup_offsets adds it back.
        let geometry = shown_window(&root).offset;
        popup.set_location(SmithayPoint::from((
            x - origin.x - geometry.x,
            y - origin.y - geometry.y,
        )));
        popup.surface_role.text_input_rectangle(
            cursor.x - x,
            cursor.y - y,
            cursor.width,
            cursor.height,
        );
    }

    pub(super) fn input_method_popup_committed(&mut self, surface: &WlSurface) {
        if compositor::get_role(surface) != Some(INPUT_POPUP_SURFACE_ROLE) {
            return;
        }
        if let Some(popup) = self
            .input_method
            .popup
            .clone()
            .filter(|p| p.wl_surface() == surface)
        {
            self.place_input_method_popup(&popup);
            self.redraw_requested.everything();
            return;
        }
        if let Some(PopupKind::InputMethod(popup)) = self.popups.find_popup(surface) {
            self.place_input_method_popup(&popup);
        }
    }
}

impl InputMethodHandler for WaylandState {
    fn keyboard_grab_requested(&mut self, keyboard: &KeyboardHandle<Self>) {
        if keyboard == &self.keyboard {
            self.stop_keyboard_delivery(false, true);
        }
    }
    fn local_text_input(
        &mut self,
        target: LocalTextInputTarget,
        serial: u32,
        update: LocalTextInputUpdate,
    ) {
        if self.input_method.suspended || self.desktop_appearance.lock_screen {
            return;
        }
        let target = Target {
            identity: target.identity,
            revision: target.revision,
        };
        if self
            .input_method
            .local
            .as_ref()
            .is_none_or(|c| c.context.target != target)
        {
            return;
        }
        let update = Update {
            delete_before: update.before,
            delete_after: update.after,
            commit: update.commit,
            preedit: update
                .preedit
                .map(|(text, cursor_begin, cursor_end)| Preedit {
                    text,
                    cursor_begin,
                    cursor_end,
                }),
        };
        self.input_method.next_transaction = self
            .input_method
            .next_transaction
            .checked_add(1)
            .expect("text transaction sequence exhausted");
        let sequence = self.input_method.next_transaction;
        self.input_method.pending_transaction = Some((sequence, target));
        self.input_method.composed = true;
        let engine = self.seat.input_method().client().map(|client| client.id());
        self.pending_client_events.push_from(
            engine,
            DesktopEvent::TextInput {
                sequence,
                transaction: Transaction {
                    target,
                    serial,
                    update,
                },
            },
        );
    }

    fn input_method_destroyed(&mut self) {
        self.reset_local_composition();
    }

    fn new_popup(&mut self, surface: InputMethodPopup) {
        if surface.local_target().is_some() {
            self.place_input_method_popup(&surface);
            self.input_method.popup = Some(surface);
            self.redraw_requested.everything();
            return;
        }
        self.input_method.popup = None;
        if let Err(error) = self
            .popups
            .track_popup(PopupKind::InputMethod(surface.clone()))
        {
            warn!(event = "input_method_popup_track_failed", %error);
            return;
        }
        self.place_input_method_popup(&surface);
        self.redraw_requested.everything();
    }

    fn dismiss_popup(&mut self, surface: InputMethodPopup) {
        if self
            .input_method
            .popup
            .as_ref()
            .is_some_and(|p| p == &surface)
        {
            self.input_method.popup = None;
        }
        let popup = PopupKind::InputMethod(surface);
        if let Ok(root) = find_popup_root_surface(&popup) {
            let _ = PopupManager::dismiss_popup(&root, &popup);
        }
        self.redraw_requested.everything();
    }

    fn popup_repositioned(&mut self, surface: InputMethodPopup) {
        self.place_input_method_popup(&surface);
        self.redraw_requested.everything();
    }

    fn parent_geometry(&self, _parent: &WlSurface) -> SmithayRectangle<i32, Logical> {
        // Placement states the popup's location against the parent surface's
        // own origin every time it places one; see `place_input_method_popup`.
        SmithayRectangle::default()
    }
}

fn subsurface_offset(surface: &WlSurface) -> SmithayPoint<i32, Logical> {
    let mut offset = SmithayPoint::from((0, 0));
    let mut current = surface.clone();
    while let Some(parent) = compositor::get_parent(&current) {
        offset += compositor::with_states(&current, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        current = parent;
    }
    offset
}

/// The desktop point an input popup of `size` stands at for a text cursor
/// at `cursor`: directly below it, above it when the display has no room
/// below but has room above, and slid sideways back inside the display.
pub(super) fn input_popup_position(
    cursor: Rect,
    size: (i32, i32),
    output: Option<Rect>,
) -> (i32, i32) {
    let (width, height) = (size.0.max(0), size.1.max(0));
    let below = cursor.y.saturating_add(cursor.height);
    let Some(output) = output else {
        return (cursor.x, below);
    };
    let bottom = output.y.saturating_add(output.height);
    let right = output.x.saturating_add(output.width);
    let above = cursor.y.saturating_sub(height);
    let y = if below.saturating_add(height) > bottom && above >= output.y {
        above
    } else {
        below
    };
    let x = cursor.x.min(right.saturating_sub(width)).max(output.x);
    (x, y.min(bottom.saturating_sub(height)).max(output.y))
}

impl Runtime {
    pub(super) fn forward_input_method_change(&mut self) {
        if self.wayland.refresh_input_method() && self.desktop_restored {
            self.dispatch_desktop_event(DesktopEvent::KeyboardChanged);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: Rect = Rect {
        x: 0,
        y: 0,
        width: 1000,
        height: 800,
    };

    fn cursor(x: i32, y: i32) -> Rect {
        Rect {
            x,
            y,
            width: 2,
            height: 20,
        }
    }

    #[test]
    fn an_input_popup_stands_below_the_text_cursor() {
        assert_eq!(
            input_popup_position(cursor(100, 200), (300, 120), Some(OUTPUT)),
            (100, 220)
        );
    }

    #[test]
    fn an_input_popup_flips_above_a_cursor_at_the_bottom_of_the_display() {
        assert_eq!(
            input_popup_position(cursor(100, 760), (300, 120), Some(OUTPUT)),
            (100, 640)
        );
    }

    #[test]
    fn an_input_popup_with_no_room_on_either_side_is_clamped_to_the_display() {
        assert_eq!(
            input_popup_position(cursor(100, 50), (300, 790), Some(OUTPUT)),
            (100, 10)
        );
    }

    #[test]
    fn an_input_popup_slides_back_inside_the_right_and_left_edges() {
        assert_eq!(
            input_popup_position(cursor(900, 200), (300, 120), Some(OUTPUT)),
            (700, 220)
        );
        let second = Rect { x: 1000, ..OUTPUT };
        assert_eq!(
            input_popup_position(cursor(990, 200), (300, 120), Some(second)),
            (1000, 220),
            "a popup is slid onto the display its window stands on"
        );
    }

    #[test]
    fn an_input_popup_wider_than_the_display_starts_at_its_left_edge() {
        assert_eq!(
            input_popup_position(cursor(500, 200), (1200, 120), Some(OUTPUT)),
            (0, 220)
        );
    }
}
