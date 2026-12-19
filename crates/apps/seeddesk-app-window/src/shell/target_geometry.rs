//! Opt-in focus observation from current owner facts, without a control-tree
//! query. One retained payload per open window and no timer or disk writes.
use super::*;
use crate::field_input::Host;
use seeddesk_ui::accessibility::geometry::FocusGeometry;
use seeddesk_ui::composition::CursorRectangle;

#[derive(Default)]
pub(super) struct Observation {
    active: bool,
    observation: u32,
    pub(super) dirty: bool,
    revision: u64,
    held: Option<FocusGeometry>,
}

impl Observation {
    pub(super) fn observe(&mut self, active: bool, observation: u32) {
        if self.active != active || self.observation != observation {
            self.observation = observation;
            self.active = active;
            self.held = None;
            self.dirty = active;
        }
    }

    fn update(&mut self, geometry: FocusGeometry) -> Option<(u64, FocusGeometry)> {
        if !self.active || self.held.as_ref() == Some(&geometry) {
            return None;
        }
        self.revision = self
            .revision
            .checked_add(1)
            .expect("geometry revision exhausted");
        self.held = Some(geometry.clone());
        Some((self.revision, geometry))
    }
}

fn field_geometry(identity: u64, area: crate::geom::Rect) -> FocusGeometry {
    FocusGeometry::visible(
        format!("field-{identity}"),
        CursorRectangle {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
        },
    )
}

impl<A: Application> Shell<A> {
    pub(super) fn observe_target_geometry(
        &mut self,
        window: WindowId,
        active: bool,
        observation: u32,
    ) {
        if let Some(index) = self.desk.index_of(window) {
            self.desk.windows[index]
                .geometry
                .observe(active, observation);
        }
    }

    /// A turn has already processed input and painted its resulting layout.
    /// Only an observed window with changed input/layout asks its owner.
    pub(super) fn sync_target_geometry(&mut self) {
        for index in 0..self.desk.windows.len() {
            let state = &self.desk.windows[index];
            if !state.geometry.active || !(state.geometry.dirty || state.due.frame()) {
                continue;
            }
            let window = state.id;
            let geometry = if self.desk.keyboard_focus() != Some(window) {
                FocusGeometry::default()
            } else if state.commands.mode.is_some() {
                state
                    .commands
                    .text_field()
                    .map(|view| field_geometry(view.field.focus_identity(), view.area))
                    .unwrap_or_default()
            } else {
                self.app
                    .focus_geometry(window)
                    .or_else(|| {
                        self.app
                            .fields(window)
                            .text_field()
                            .map(|view| field_geometry(view.field.focus_identity(), view.area))
                    })
                    .unwrap_or_default()
            };
            let geometry = if geometry.valid() {
                geometry
            } else {
                FocusGeometry::default()
            };
            let state = &mut self.desk.windows[index];
            state.geometry.dirty = false;
            let Some((revision, geometry)) = state.geometry.update(geometry) else {
                continue;
            };
            let Shown::Surface(surface) = &state.shown else {
                continue;
            };
            let Some(provider) = surface
                .inspector
                .as_ref()
                .filter(|provider| provider.version() >= 5)
            else {
                continue;
            };
            let rectangle = geometry.rectangle.unwrap_or_default();
            let availability = if geometry.rectangle.is_some() {
                1
            } else if geometry.offscreen {
                2
            } else {
                0
            };
            provider.target_geometry(
                state.geometry.observation,
                (revision >> 32) as u32,
                revision as u32,
                geometry.target,
                availability,
                rectangle.x,
                rectangle.y,
                rectangle.width,
                rectangle.height,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_publishes_only_changes_and_a_new_token_requires_a_fresh_baseline() {
        let mut observation = Observation::default();
        let first = field_geometry(8, crate::geom::Rect::new(10, 20, 100, 30));
        assert!(observation.update(first.clone()).is_none());
        observation.observe(true, 10);
        assert_eq!(observation.update(first.clone()), Some((1, first.clone())));
        assert!(observation.update(first.clone()).is_none());
        observation.observe(false, 11);
        assert!(observation.update(first.clone()).is_none());
        observation.observe(true, 12);
        assert_eq!(observation.update(first.clone()), Some((2, first.clone())));
        let other_owner = field_geometry(9, crate::geom::Rect::new(10, 20, 100, 30));
        assert_ne!(other_owner.target, first.target);
        assert_eq!(
            observation.update(other_owner.clone()),
            Some((3, other_owner))
        );
    }
}
