//! Translate the current participating page's actual target, never inspection
//! nodes. The wrapper supplies one monotonic incarnation map across pages.
use super::*;
use seeddesk_ui::accessibility::pointer::{PointerOperation, PointerTarget};

#[derive(Default)]
pub(super) struct Observation {
    pub(super) enabled: bool,
    pub(super) current: Option<(PageId, Rect, PointerTarget, PointerTarget)>,
    revision: u64,
}
impl Shell {
    pub fn observe_pointer_assistance(&mut self, enabled: bool) {
        let observation = self.pointer_assist.get_mut();
        observation.enabled = enabled;
        observation.current = None;
        if let Some(page) = self.current() {
            page.observe_pointer_assistance(enabled);
        }
    }
    pub fn pointer_target(&self, x: f64, y: f64) -> Option<PointerTarget> {
        let mut observation = self.pointer_assist.borrow_mut();
        if !observation.enabled {
            return None;
        }
        let area = layout::page(self);
        let local = (!self.leaving.asking() && self.capture.is_none() && area.holds(x, y))
            .then(|| {
                self.current_ref()?
                    .pointer_target(x - f64::from(area.x), y - f64::from(area.y))
            })
            .flatten();
        let Some(local) = local else {
            observation.current = None;
            return None;
        };
        if let Some((page, previous_area, source, target)) = observation.current.as_ref() {
            if *page == self.selected && *previous_area == area && source == &local {
                return Some(target.clone());
            }
        }
        let Some(revision) = observation.revision.checked_add(1) else {
            observation.current = None;
            return None;
        };
        observation.revision = revision;
        let mut target = local.clone();
        target.identity = format!("settings-control-{revision}");
        target.revision = revision;
        target.rectangle.x = target.rectangle.x.checked_add(area.x)?;
        target.rectangle.y = target.rectangle.y.checked_add(area.y)?;
        observation.current = Some((self.selected, area, local, target.clone()));
        Some(target)
    }
    pub fn assist_pointer(
        &mut self,
        target: &PointerTarget,
        operation: PointerOperation,
        position: (f64, f64),
    ) -> bool {
        if self.pointer_target(position.0, position.1).as_ref() != Some(target) {
            return false;
        }
        let Some((_, _, local, _)) = self.pointer_assist.borrow().current.clone() else {
            return false;
        };
        let area = layout::page(self);
        self.current().is_some_and(|page| {
            page.assist_pointer(
                &local,
                operation,
                (
                    position.0 - f64::from(area.x),
                    position.1 - f64::from(area.y),
                ),
            )
        })
    }
}
