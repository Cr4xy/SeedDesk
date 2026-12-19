//! Rich tools reserve their physical gesture without synthesizing a pointer.
use super::{TabletToolEventKind as Kind, TabletToolId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Tool {
    tip: bool,
    buttons: BTreeSet<u32>,
    suppressed: bool,
}
impl Tool {
    fn held(&self) -> bool {
        self.tip || !self.buttons.is_empty()
    }
}
#[derive(Default)]
pub(super) struct Holds {
    tools: BTreeMap<TabletToolId, Tool>,
    owner: Option<TabletToolId>,
}
impl Holds {
    pub(super) fn owns_pointer(&self) -> bool {
        self.owner.is_some()
    }
    pub(super) fn owns(&self, tool: TabletToolId) -> bool {
        self.owner == Some(tool)
    }
    pub(super) fn suppressed(&self, tool: TabletToolId) -> bool {
        self.tools.get(&tool).is_some_and(|tool| tool.suppressed)
    }
    pub(super) fn update(&mut self, id: TabletToolId, kind: Kind, occupied: bool) {
        if matches!(kind, Kind::ProximityIn { .. }) {
            if self.tools.len() < 64 {
                self.tools.entry(id).or_default();
            }
            return;
        }
        if matches!(kind, Kind::Cancel | Kind::Removed | Kind::ProximityOut) {
            self.tools.remove(&id);
            if self.owner == Some(id) {
                self.owner = None;
            }
            return;
        }
        let Some(tool) = self.tools.get_mut(&id) else {
            return;
        };
        let held = tool.held();
        match kind {
            Kind::Down { .. } => tool.tip = true,
            Kind::Up => tool.tip = false,
            Kind::Button {
                button,
                pressed: true,
                ..
            } => {
                tool.buttons.insert(button);
            }
            Kind::Button {
                button,
                pressed: false,
                ..
            } => {
                tool.buttons.remove(&button);
            }
            _ => return,
        }
        if !held && tool.held() {
            tool.suppressed = occupied || self.owner.is_some_and(|owner| owner != id);
            if !tool.suppressed {
                self.owner = Some(id);
            }
        }
        if !tool.held() {
            tool.suppressed = false;
            if self.owner == Some(id) {
                self.owner = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rich_tip_and_barrel_holds_are_source_owned_and_rejection_is_sticky() {
        let mut holds = Holds::default();
        let id = TabletToolId(1);
        holds.update(id, Kind::ProximityIn { serial: 1 }, false);
        holds.update(id, Kind::Down { serial: 2 }, true);
        holds.update(
            id,
            Kind::Button {
                serial: 3,
                button: 331,
                pressed: true,
            },
            false,
        );
        holds.update(id, Kind::Up, false);
        assert!(!holds.owns_pointer());
        holds.update(
            id,
            Kind::Button {
                serial: 4,
                button: 331,
                pressed: false,
            },
            false,
        );
        holds.update(
            id,
            Kind::Button {
                serial: 5,
                button: 273,
                pressed: true,
            },
            false,
        );
        holds.update(id, Kind::Down { serial: 6 }, false);
        holds.update(
            id,
            Kind::Button {
                serial: 7,
                button: 273,
                pressed: false,
            },
            false,
        );
        assert!(holds.owns(id));
        holds.update(id, Kind::Removed, false);
        assert!(!holds.owns_pointer());
    }
}
