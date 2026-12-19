//! Generic assisted pointer authority. The owner confirms and executes in one
//! dispatch; the broker never fabricates a physical button or activation serial.
use super::*;
use crate::desktop_protocol::{
    DesktopPointerAssistance, PointerAssistRequest, PointerOperation, PointerTarget,
};
use seeddesk_ui::accessibility::pointer::{PointerRectangle, POINTER_OPERATIONS};

#[derive(Clone, PartialEq)]
struct Owner {
    provider: WidgetInspector,
    window: u64,
    placement: SurfacePlacement,
}

struct Pending {
    wire: u32,
    request: PointerAssistRequest,
}

/// Separate source ownership: no entry is added to `pressed_pointer_buttons`,
/// libinput's per-device accounting, a keypad hold, or an activation grant.
#[derive(Default)]
pub(super) struct AssistedPointer {
    state: DesktopPointerAssistance,
    owner: Option<Owner>,
    local_target: Option<PointerTarget>,
    lease: Option<PointerAssistRequest>,
    pending: Option<Pending>,
    generation: Option<u32>,
    keyboard_epoch: u64,
    keyboard_group: u32,
    focus: Option<u64>,
    next_wire: u32,
    last_request: u64,
    motion_dirty: bool,
    new_local_motion: bool,
    changed: bool,
    awaiting_target: bool,
    revision: u64,
    device_serial: Option<u64>,
    exhausted: bool,
}

impl WaylandState {
    /// Only called for motion carried by an actual local input receipt.
    pub(super) fn note_assisted_local_motion(&mut self) {
        if !self.input_access.pointer_assistance {
            return;
        }
        let Some(serial) = self.pointer_assist.state.motion_serial.checked_add(1) else {
            self.exhaust_assisted_pointer();
            return;
        };
        self.pointer_assist.state.motion_serial = serial;
        self.pointer_assist.motion_dirty = true;
        self.pointer_assist.new_local_motion = true;
        self.pointer_assist.state.target = None;
        self.pointer_assist.changed = true;
    }

    fn exhaust_assisted_pointer(&mut self) {
        self.retire_assisted_pointer();
        self.pointer_assist.exhausted = true;
        self.pointer_assist.state.context = 0;
        self.pointer_assist.changed = true;
    }

    pub(super) fn note_assisted_pointer_device_map(&mut self, serial: u64) {
        if !self.input_access.pointer_assistance {
            return;
        }
        if self.pointer_assist.device_serial.replace(serial) != Some(serial) {
            self.invalidate_assisted_pointer_context();
        }
    }

    pub(super) fn invalidate_assisted_pointer_context(&mut self) {
        if !self.input_access.pointer_assistance && self.pointer_assist.state.context == 0 {
            return;
        }
        self.retire_assisted_pointer();
        let assisted = &mut self.pointer_assist;
        assisted.state.context = assisted.state.context.checked_add(1).unwrap_or_else(|| {
            assisted.exhausted = true;
            0
        });
        assisted.state.motion_serial = 0;
        assisted.state.target = None;
        assisted.local_target = None;
        assisted.motion_dirty = true;
        assisted.new_local_motion = false;
        assisted.changed = true;
    }

    pub(super) fn retire_assisted_pointer(&mut self) {
        let assisted = &mut self.pointer_assist;
        if let Some(owner) = assisted
            .owner
            .as_ref()
            .filter(|owner| owner.provider.is_alive())
        {
            // Cancellation is ordered before any subsequent real pointer
            // input on this connection, and never becomes a release or drop.
            if let Some(lease) = assisted
                .lease
                .as_ref()
                .or_else(|| assisted.pending.as_ref().map(|pending| &pending.request))
            {
                if lease.operation == PointerOperation::BeginDrag || assisted.lease.is_some() {
                    owner.provider.assist_pointer(
                        0,
                        assisted.state.observation,
                        0,
                        0,
                        "".into(),
                        PointerOperation::Cancel as u32,
                        0,
                        0.0,
                        0.0,
                    );
                }
            }
        }
        if let Some(pending) = assisted.pending.take() {
            self.pending_client_events
                .push(DesktopEvent::PointerAssistResult {
                    request: pending.request.request,
                    accepted: false,
                });
        }
        assisted.lease = None;
    }

    fn assisted_owner(&self) -> Option<Owner> {
        let point = self.physical_pointer.position();
        let (surface, _) = self.pointer_focus_at(point)?;
        let window = self.window_drawing(&surface)?;
        let record = self
            .windows
            .iter()
            .find(|record| record.id == window && record.presented())?;
        // A registered toplevel cannot speak for another surface or popup.
        // Those owners may opt in separately in a later extension.
        if record.surface().as_ref() != Some(&surface)
            || self.window_client_is_controlled(window)
            || self.pointer.current_focus().as_ref().map(|focus| &focus.0) != Some(&surface)
        {
            return None;
        }
        let provider = self.widget_inspector_of(&surface)?.clone();
        (provider.version() >= 6 && provider.is_alive()).then(|| Owner {
            provider,
            window,
            placement: record.placement(),
        })
    }

    /// Reconcile only at existing input, client-dispatch and desktop-apply
    /// boundaries. Disabled state has no provider, timer or recurring work.
    pub(super) fn synchronize_assisted_pointer(&mut self) {
        let generation = self.desktop.worker_identity();
        let enabled = !self.pointer_assist.exhausted
            && self.input_access.pointer_assistance
            && !self.input_access.local_only
            && self.desktop_error.is_none()
            && !self.desktop_appearance.lock_screen
            && self.desktop_appearance.scene_plane != ScenePlane::Exclusive
            && !self.pointer_route_held();
        if !enabled {
            if self.pointer_assist.owner.is_some()
                || self.pointer_assist.lease.is_some()
                || self.pointer_assist.pending.is_some()
                || self.pointer_assist.state.context != 0
            {
                self.retire_assisted_pointer();
                if let Some(owner) = self
                    .pointer_assist
                    .owner
                    .take()
                    .filter(|owner| owner.provider.is_alive())
                {
                    owner
                        .provider
                        .observe_pointer_target(0, self.pointer_assist.state.observation);
                }
                self.pointer_assist.local_target = None;
                self.pointer_assist.state.target = None;
                self.pointer_assist.state.context = 0;
                self.pointer_assist.awaiting_target = false;
                self.pointer_assist.changed = true;
            }
            return;
        }
        let position = self.physical_pointer.position();
        // Inspection shell art may intentionally keep the client's hover focus.
        // That client cannot authorize actions through the covering shell.
        let claimed =
            point_claimed_by_shell(&self.desktop_scene, &self.desktop_scene_rasters, position);
        let owner = (!claimed).then(|| self.assisted_owner()).flatten();
        // This aid owns pointer focus. Keyboard focus is a different target;
        // an admitted click may focus its window without revoking itself.
        let focus = (!claimed).then(|| self.pointer_focused_window()).flatten();
        let physical_hold = !self.pressed_pointer_buttons.is_empty();
        if self.pointer_assist.state.position != position {
            self.pointer_assist.state.position = position;
            self.pointer_assist.changed = true;
        }
        let context_changed = self.pointer_assist.generation != generation
            || self.pointer_assist.keyboard_epoch != self.desktop_keyboard.epoch
            || self.pointer_assist.keyboard_group != self.desktop_keyboard.group
            || self.pointer_assist.focus != focus
            || self.pointer_assist.owner != owner
            || self.pointer_assist.state.context == 0;
        if context_changed || physical_hold {
            self.retire_assisted_pointer();
        }
        if context_changed {
            if let Some(previous) = self.pointer_assist.owner.as_ref().filter(|previous| {
                Some(*previous) != owner.as_ref() && previous.provider.is_alive()
            }) {
                previous
                    .provider
                    .observe_pointer_target(0, self.pointer_assist.state.observation);
            }
            let assisted = &mut self.pointer_assist;
            if assisted.generation != generation {
                assisted.last_request = 0;
            }
            if !assisted.new_local_motion {
                assisted.state.motion_serial = 0;
            }
            assisted.generation = generation;
            assisted.keyboard_epoch = self.desktop_keyboard.epoch;
            assisted.keyboard_group = self.desktop_keyboard.group;
            assisted.focus = focus;
            assisted.owner = owner;
            assisted.revision = 0;
            assisted.awaiting_target = false;
            assisted.state.window = focus;
            assisted.state.context = assisted.state.context.checked_add(1).unwrap_or_else(|| {
                assisted.exhausted = true;
                0
            });
            assisted.state.target = None;
            assisted.local_target = None;
            assisted.motion_dirty = true;
            assisted.changed = true;
        }
        if self.pointer_assist.state.physical_hold != physical_hold {
            self.pointer_assist.state.physical_hold = physical_hold;
            self.pointer_assist.changed = true;
        }
        if self.pointer_assist.motion_dirty {
            self.pointer_assist.motion_dirty = false;
            let assisted = &mut self.pointer_assist;
            let Some(observation) = assisted.state.observation.checked_add(1) else {
                assisted.state.context = 0;
                assisted.exhausted = true;
                assisted.changed = true;
                return;
            };
            assisted.state.observation = observation;
            if let Some(owner) = assisted.owner.as_ref() {
                assisted.awaiting_target = true;
                owner.provider.observe_pointer_target(1, observation);
                if assisted.pending.is_none() && assisted.lease.is_some() {
                    let at = owner.placement.to_surface(self.physical_pointer.position());
                    owner.provider.assist_pointer(
                        0,
                        observation,
                        0,
                        0,
                        "".into(),
                        PointerOperation::Motion as u32,
                        0,
                        at.x,
                        at.y,
                    );
                }
            }
        }
        self.pointer_assist.new_local_motion = false;
    }

    pub(super) fn accept_pointer_target(
        &mut self,
        provider: &WidgetInspector,
        observation: u32,
        target: PointerTarget,
    ) {
        let PointerTarget {
            revision,
            identity,
            operations,
            control,
            rectangle,
        } = target;
        let assisted = &mut self.pointer_assist;
        let Some(owner) = assisted
            .owner
            .as_ref()
            .filter(|owner| owner.provider == *provider)
        else {
            return;
        };
        if observation != assisted.state.observation || assisted.state.context == 0 {
            return;
        }
        if revision != 0 && revision < assisted.revision {
            return;
        }
        assisted.revision = assisted.revision.max(revision);
        if std::mem::take(&mut assisted.awaiting_target) {
            assisted.changed = true;
        }
        let at = owner.placement.to_surface(self.physical_pointer.position());
        let target = (rectangle.x.checked_add(rectangle.width).is_some()
            && rectangle.y.checked_add(rectangle.height).is_some()
            && revision != 0
            && !identity.is_empty()
            && operations != 0
            && operations & !POINTER_OPERATIONS == 0
            && rectangle.contains(at.x, at.y))
        .then_some(PointerTarget {
            identity,
            revision,
            rectangle,
            operations,
            control,
        });
        let desktop_target = target.as_ref().and_then(|target| {
            let placed = owner.placement.covering_rectangle(SmithayRectangle::new(
                (target.rectangle.x, target.rectangle.y).into(),
                (target.rectangle.width, target.rectangle.height).into(),
            ));
            (placed.width > 0 && placed.height > 0).then(|| PointerTarget {
                rectangle: PointerRectangle {
                    x: placed.x,
                    y: placed.y,
                    width: placed.width,
                    height: placed.height,
                },
                ..target.clone()
            })
        });
        assisted.local_target = target;
        if assisted.state.target != desktop_target {
            assisted.state.target = desktop_target;
            assisted.changed = true;
        }
    }

    pub(super) fn assist_pointer(&mut self, request: PointerAssistRequest) {
        self.synchronize_assisted_pointer();
        if request.operation == PointerOperation::Cancel {
            let owns = self
                .pointer_assist
                .lease
                .as_ref()
                .is_some_and(|lease| lease.gesture == request.gesture)
                || self
                    .pointer_assist
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.request.gesture == request.gesture);
            if owns {
                self.retire_assisted_pointer();
            }
            return;
        }
        let assisted = &self.pointer_assist;
        let valid = request.request > assisted.last_request
            && request.gesture != 0
            && assisted.pending.is_none()
            && assisted.state.context != 0
            && request.context == assisted.state.context
            && request.motion_serial != 0
            && request.motion_serial == assisted.state.motion_serial
            && request.window == assisted.state.window
            && request.observation == assisted.state.observation
            && (request.target == assisted.state.target
                || (assisted.owner.is_none()
                    && assisted.state.window.is_none()
                    && request.target.as_ref().is_some_and(|target| {
                        target
                            .rectangle
                            .contains(assisted.state.position.x, assisted.state.position.y)
                    })))
            && !assisted.state.physical_hold
            && request
                .target
                .as_ref()
                .is_some_and(|target| target.supports(request.operation))
            && match request.operation {
                PointerOperation::Drop => assisted
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.gesture == request.gesture),
                PointerOperation::PrimaryClick
                | PointerOperation::SecondaryClick
                | PointerOperation::BeginDrag => {
                    assisted.lease.is_none() && request.gesture == request.request
                }
                _ => false,
            };
        if valid && assisted.owner.is_none() && assisted.state.window.is_none() {
            // The generation owns shell targets. Admission proves only the
            // fresh local pointer context; the owner reconfirms its retained
            // control in the result dispatch before executing it atomically.
            let assisted = &mut self.pointer_assist;
            assisted.last_request = request.request;
            match request.operation {
                PointerOperation::BeginDrag => assisted.lease = Some(request.clone()),
                PointerOperation::Drop => assisted.lease = None,
                _ => {}
            }
            self.pending_client_events
                .push(DesktopEvent::PointerAssistResult {
                    request: request.request,
                    accepted: true,
                });
            return;
        }
        let owner = valid.then(|| self.pointer_assist.owner.clone()).flatten();
        let Some(owner) = owner else {
            self.pending_client_events
                .push(DesktopEvent::PointerAssistResult {
                    request: request.request,
                    accepted: false,
                });
            return;
        };
        let assisted = &mut self.pointer_assist;
        let Some(wire) = assisted.next_wire.checked_add(1) else {
            self.pending_client_events
                .push(DesktopEvent::PointerAssistResult {
                    request: request.request,
                    accepted: false,
                });
            return;
        };
        assisted.next_wire = wire;
        assisted.last_request = request.request;
        let Some(target) = assisted.local_target.as_ref() else {
            return;
        };
        let at = owner.placement.to_surface(self.physical_pointer.position());
        owner.provider.assist_pointer(
            wire,
            assisted.state.observation,
            (target.revision >> 32) as u32,
            target.revision as u32,
            target.identity.clone(),
            request.operation as u32,
            target.control as u32,
            at.x,
            at.y,
        );
        assisted.pending = Some(Pending { wire, request });
    }

    pub(super) fn accept_pointer_assist_result(
        &mut self,
        provider: &WidgetInspector,
        wire: u32,
        accepted: bool,
    ) {
        if wire == 0 {
            if !accepted
                && self
                    .pointer_assist
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.provider == *provider)
                && self.pointer_assist.lease.is_some()
            {
                self.invalidate_assisted_pointer_context();
            }
            return;
        }
        let assisted = &mut self.pointer_assist;
        if !assisted
            .owner
            .as_ref()
            .is_some_and(|owner| owner.provider == *provider)
            || !assisted
                .pending
                .as_ref()
                .is_some_and(|pending| pending.wire == wire)
        {
            return;
        }
        let pending = assisted.pending.take().expect("matching operation");
        if accepted && pending.request.operation == PointerOperation::BeginDrag {
            assisted.lease = Some(pending.request.clone());
        } else if pending.request.operation == PointerOperation::Drop {
            // A refused drop must cancel; it is never converted to a release.
            if !accepted {
                if let Some(owner) = assisted.owner.as_ref() {
                    owner.provider.assist_pointer(
                        0,
                        assisted.state.observation,
                        0,
                        0,
                        "".into(),
                        PointerOperation::Cancel as u32,
                        0,
                        0.0,
                        0.0,
                    );
                }
            }
            assisted.lease = None;
        }
        self.pending_client_events
            .push(DesktopEvent::PointerAssistResult {
                request: pending.request.request,
                accepted,
            });
    }
}

impl Runtime {
    pub(super) fn forward_pointer_assistance(&mut self) {
        self.wayland.synchronize_assisted_pointer();
        let assisted = &mut self.wayland.pointer_assist;
        if assisted.changed
            && (!assisted.awaiting_target
                || assisted.state.physical_hold
                || assisted.state.context == 0)
        {
            assisted.changed = false;
            self.dispatch_desktop_event(DesktopEvent::PointerAssistanceChanged {
                state: self.wayland.pointer_assist.state.clone(),
            });
        }
        self.forward_client_events();
    }
}
