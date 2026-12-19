//! Owner-atomic pointer assistance. The current model is reconfirmed in the
//! same dispatch that executes it. No input serial or physical press is made.
use super::*;
use seeddesk_ui::accessibility::pointer::{PointerControl, PointerOperation, PointerTarget};

#[derive(Default)]
pub(super) struct Observation {
    enabled: bool,
    token: u32,
    position: Option<(f64, f64)>,
    current: Option<PointerTarget>,
    published: bool,
    held: Option<PointerTarget>,
    pub(super) dirty: bool,
}

impl<A: Application> Shell<A> {
    pub(super) fn observe_pointer_target(&mut self, window: WindowId, enabled: bool, token: u32) {
        if !enabled {
            self.cancel_assisted_pointer(window);
        }
        if self
            .desk
            .state(window)
            .is_some_and(|shown| shown.pointer_assist.enabled != enabled)
        {
            if enabled {
                self.desk.pointer_observations += 1;
            } else {
                self.desk.pointer_observations -= 1;
            }
            self.app.observe_pointer_assistance(window, enabled);
        }
        if let Some(shown) = self.desk.state_mut(window) {
            if !enabled {
                shown.pointer_assist = Observation::default();
            }
            shown.pointer_assist.enabled = enabled;
            shown.pointer_assist.token = token;
            shown.pointer_assist.current = None;
            shown.pointer_assist.published = false;
            shown.pointer_assist.dirty = enabled;
        }
        self.publish_pointer_target(window);
    }

    pub(super) fn note_assisted_pointer(&mut self, window: WindowId, event: &PointerEvent) {
        if matches!(
            event.kind,
            PointerEventKind::Press { .. } | PointerEventKind::Leave { .. }
        ) {
            self.cancel_assisted_pointer(window);
        }
        if let Some(shown) = self.desk.state_mut(window) {
            let observation = &mut shown.pointer_assist;
            if observation.enabled {
                observation.position = (!matches!(event.kind, PointerEventKind::Leave { .. }))
                    .then_some(event.position);
                observation.dirty = true;
            }
        }
    }

    pub(super) fn publish_pointer_target(&mut self, window: WindowId) {
        let Some(shown) = self.desk.state(window) else {
            return;
        };
        let observation = &shown.pointer_assist;
        if !observation.enabled || !observation.dirty {
            return;
        }
        let target = observation.position.and_then(|(x, y)| {
            // A command overlay or refused frame covers the app's model.
            if shown.commands.mode.is_some() || shown.refused.is_some() {
                return None;
            }
            self.app.pointer_target(window, x, y).filter(|target| {
                target.rectangle.contains(x, y)
                    && target.operations != 0
                    && target.operations & !seeddesk_ui::accessibility::pointer::POINTER_OPERATIONS
                        == 0
                    && target.revision != 0
                    && !target.identity.is_empty()
            })
        });
        if observation.published && observation.current == target {
            if let Some(shown) = self.desk.state_mut(window) {
                shown.pointer_assist.dirty = false;
            }
            return;
        }
        let token = observation.token;
        let proxy = shown
            .on_screen()
            .and_then(|surface| surface.inspector.clone());
        if let Some(proxy) = proxy.filter(|proxy| proxy.version() >= 6) {
            if let Some(target) = target.as_ref() {
                let rect = target.rectangle;
                proxy.pointer_target(
                    token,
                    (target.revision >> 32) as u32,
                    target.revision as u32,
                    target.identity.clone(),
                    target.operations,
                    target.control as u32,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                );
            } else {
                proxy.pointer_target(token, 0, 0, String::new(), 0, 0, 0, 0, 0, 0);
            }
        }
        if let Some(shown) = self.desk.state_mut(window) {
            shown.pointer_assist.current = target;
            shown.pointer_assist.published = true;
            shown.pointer_assist.dirty = false;
        }
    }

    pub(super) fn sync_pointer_assistance(&mut self) {
        if self.desk.pointer_observations == 0 {
            return;
        }
        for index in 0..self.desk.windows.len() {
            let shown = &self.desk.windows[index];
            if shown.pointer_assist.enabled && shown.pointer_assist.dirty {
                self.publish_pointer_target(shown.id);
            }
        }
    }

    pub(super) fn cancel_assisted_pointer(&mut self, window: WindowId) {
        let held = self
            .desk
            .state_mut(window)
            .and_then(|shown| shown.pointer_assist.held.take());
        if let Some(held) = held {
            self.app.assist_pointer(
                &mut self.desk,
                window,
                Some(&held),
                &held,
                PointerOperation::Cancel,
                (0.0, 0.0),
            );
            self.desk.redraw(window);
        }
    }

    /// The protocol calls this directly; tests exercise this exact owner path.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn assisted_pointer_action(
        &mut self,
        window: WindowId,
        observation: u32,
        identity: &str,
        revision: u64,
        control: PointerControl,
        operation: PointerOperation,
        position: (f64, f64),
    ) -> bool {
        if operation == PointerOperation::Cancel {
            self.cancel_assisted_pointer(window);
            return true;
        }
        let Some(shown) = self.desk.state(window) else {
            return false;
        };
        if !shown.pointer_assist.enabled
            || shown.pointer_assist.token != observation
            || shown.refused.is_some()
            || shown.commands.mode.is_some()
            || self.desk.press_serial.is_some()
            || self.desk.held_window().is_some()
        {
            return false;
        }
        let held = shown.pointer_assist.held.clone();
        let expected = shown.pointer_assist.current.clone();
        if operation == PointerOperation::Motion {
            let Some(held) = held else {
                return false;
            };
            let accepted = self.app.assist_pointer(
                &mut self.desk,
                window,
                Some(&held),
                &held,
                operation,
                position,
            );
            if !accepted {
                self.cancel_assisted_pointer(window);
            }
            self.desk.redraw(window);
            return accepted;
        }
        let (x, y) = position;
        let Some(target) = self.app.pointer_target(window, x, y).filter(|target| {
            Some(target) == expected.as_ref()
                && target.identity == identity
                && target.revision == revision
                && target.control == control
                && target.rectangle.contains(x, y)
                && target.supports(operation)
        }) else {
            return false;
        };
        if match operation {
            PointerOperation::Drop => held.is_none(),
            PointerOperation::BeginDrag
            | PointerOperation::PrimaryClick
            | PointerOperation::SecondaryClick => held.is_some(),
            _ => true,
        } {
            return false;
        }
        // No event-loop turn, pending callback, external request or second
        // lookup can replace the owner model between this check and action.
        let accepted = self.app.assist_pointer(
            &mut self.desk,
            window,
            held.as_ref(),
            &target,
            operation,
            position,
        );
        if accepted {
            if let Some(shown) = self.desk.state_mut(window) {
                match operation {
                    PointerOperation::BeginDrag => shown.pointer_assist.held = Some(target),
                    PointerOperation::Drop => shown.pointer_assist.held = None,
                    _ => {}
                }
            }
        } else if operation == PointerOperation::Drop {
            self.cancel_assisted_pointer(window);
        }
        self.desk.redraw(window);
        accepted
    }
}

#[cfg(test)]
#[path = "pointer_assist_tests.rs"]
mod tests;
