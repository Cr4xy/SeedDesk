//! Actual retained row identity for opt-in pointer assistance. No inventory
//! tree, label, row index or keyboard focus is used as input authority.
use super::*;
use seeddesk_ui::accessibility::pointer::{PointerRectangle, PointerTarget, POINTER_PRIMARY_CLICK};

#[derive(Default)]
pub(super) struct PointerMap {
    rows: Vec<(Row, Rect, bool, u64)>,
    sequence: u64,
    revision: u64,
}

impl App {
    /// Explicit controller row IDs, never inferred from labels or inventory.
    /// Call when installing the controller view; ordinary forms leave it empty.
    pub fn set_pointer_assistance_controls(&mut self, resume: Option<&str>, cancel: Option<&str>) {
        let controls = [resume.map(str::to_owned), cancel.map(str::to_owned)];
        if controls != self.pointer_assistance_controls {
            self.pointer_assistance_controls = controls;
            if let Some(cache) = self.pointer_assist.get_mut().as_mut() {
                cache.rows.clear();
            }
        }
    }
    fn pointer_control(&self, row: &str) -> seeddesk_ui::accessibility::pointer::PointerControl {
        use seeddesk_ui::accessibility::pointer::PointerControl;
        if self.pointer_assistance_controls[0].as_deref() == Some(row) {
            PointerControl::Resume
        } else if self.pointer_assistance_controls[1].as_deref() == Some(row) {
            PointerControl::Cancel
        } else {
            PointerControl::Ordinary
        }
    }
    pub fn observe_pointer_assistance(&mut self, enabled: bool) {
        *self.pointer_assist.borrow_mut() = enabled.then(PointerMap::default);
    }

    pub fn pointer_target(&self, x: f64, y: f64) -> Option<PointerTarget> {
        let mut cache = self.pointer_assist.borrow_mut();
        let cache = cache.as_mut()?;
        if self.leaving.question().is_some() || self.picker.is_some() || self.dropdown.is_some() {
            if !cache.rows.is_empty() {
                cache.rows.clear();
                cache.revision = cache.revision.checked_add(1)?;
            }
            return None;
        }
        let current = self
            .layout()
            .into_iter()
            .filter_map(|(index, rectangle)| {
                let row = &self.view.rows[index];
                (!row.personal
                    && (row.kind.pressable() || matches!(row.kind, RowKind::Dropdown(_))))
                .then(|| (row.clone(), self.visible_rect(rectangle), self.enabled(row)))
            })
            .collect::<Vec<_>>();
        let unchanged = current.len() == cache.rows.len()
            && current.iter().zip(&cache.rows).all(
                |((row, rectangle, enabled), (old, area, available, _))| {
                    row == old && rectangle == area && enabled == available
                },
            );
        if !unchanged {
            let previous = std::mem::take(&mut cache.rows);
            for (row, rectangle, enabled) in current {
                let incarnation = previous
                    .iter()
                    .find(|(old, area, available, _)| {
                        old == &row && area == &rectangle && *available == enabled
                    })
                    .map(|(_, _, _, incarnation)| *incarnation);
                let incarnation = match incarnation {
                    Some(incarnation) => incarnation,
                    None => {
                        cache.sequence = cache.sequence.checked_add(1)?;
                        cache.sequence
                    }
                };
                cache.rows.push((row, rectangle, enabled, incarnation));
            }
            cache.revision = cache.revision.checked_add(1)?;
        }
        let (row, rectangle, enabled, incarnation) = cache
            .rows
            .iter()
            .find(|(_, rectangle, _, _)| rectangle.holds(x, y))?;
        enabled.then(|| PointerTarget {
            identity: format!("control-{incarnation}"),
            revision: cache.revision,
            rectangle: PointerRectangle {
                x: rectangle.x,
                y: rectangle.y,
                width: rectangle.width,
                height: rectangle.height,
            },
            operations: POINTER_PRIMARY_CLICK,
            control: self.pointer_control(&row.id),
        })
    }

    pub fn assisted_click(&mut self, target: &PointerTarget, position: (f64, f64)) -> bool {
        if self.pointer_target(position.0, position.1).as_ref() != Some(target) {
            return false;
        }
        // The real form input handlers run atomically against the very model
        // just reconfirmed. No device serial or pending worker reply intervenes.
        self.pointer_moved(position.0, position.1);
        self.press(position.0, position.1);
        self.release(position.0, position.1);
        true
    }
}
