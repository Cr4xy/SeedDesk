//! Surface-owned touch contacts and the single-contact adapter for existing controls.
#![forbid(unsafe_code)]

use smithay_client_toolkit::seat::pointer::{
    PointerEventKind, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down {
        id: i32,
        serial: u32,
        time: u32,
        position: (f64, f64),
    },
    Motion {
        id: i32,
        time: u32,
        position: (f64, f64),
    },
    Up {
        id: i32,
        serial: u32,
        time: u32,
    },
    Shape {
        id: i32,
        major: f64,
        minor: f64,
    },
    Orientation {
        id: i32,
        degrees: f64,
    },
    Frame,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct Contact<T> {
    pub target: T,
    pub position: (f64, f64),
    /// Chosen on down and retained until up, never renegotiated on motion.
    pub claimed: bool,
}

#[derive(Clone, Debug)]
pub struct Pointer<T> {
    pub target: T,
    pub position: (f64, f64),
    pub kind: PointerEventKind,
}

/// A contact never changes its target. Only the first contact of a sequence
/// may emulate a pointer; lifting it does not promote a second finger.
pub struct Contacts<T> {
    contacts: BTreeMap<i32, Contact<T>>,
    primary: Option<i32>,
}

impl<T> Default for Contacts<T> {
    fn default() -> Self {
        Self {
            contacts: BTreeMap::new(),
            primary: None,
        }
    }
}

impl<T: Copy + Eq> Contacts<T> {
    pub fn get(&self, id: i32) -> Option<Contact<T>> {
        self.contacts.get(&id).copied()
    }
    pub fn targets(&self) -> Vec<T> {
        let mut targets = Vec::new();
        for contact in self.contacts.values() {
            if !targets.contains(&contact.target) {
                targets.push(contact.target);
            }
        }
        targets
    }
    pub fn owns_pointer(&self) -> bool {
        self.primary.is_some()
    }
    pub fn accepts_down(&self, id: i32, position: (f64, f64)) -> bool {
        !self.contacts.contains_key(&id) && self.contacts.len() < 64 && finite(position)
    }
    pub fn down(
        &mut self,
        target: T,
        id: i32,
        position: (f64, f64),
        serial: u32,
        time: u32,
        claimed: bool,
    ) -> Vec<Pointer<T>> {
        if !self.accepts_down(id, position) {
            return Vec::new();
        }
        let first = self.contacts.is_empty();
        self.contacts.insert(
            id,
            Contact {
                target,
                position,
                claimed,
            },
        );
        if !first || claimed {
            return Vec::new();
        }
        self.primary = Some(id);
        vec![
            Pointer {
                target,
                position,
                kind: PointerEventKind::Enter { serial },
            },
            Pointer {
                target,
                position,
                kind: PointerEventKind::Press {
                    serial,
                    time,
                    button: BTN_LEFT,
                },
            },
        ]
    }
    pub fn motion(&mut self, id: i32, position: (f64, f64), time: u32) -> Vec<Pointer<T>> {
        if !finite(position) {
            return Vec::new();
        }
        let Some(contact) = self.contacts.get_mut(&id) else {
            return Vec::new();
        };
        contact.position = position;
        if self.primary != Some(id) {
            return Vec::new();
        }
        vec![Pointer {
            target: contact.target,
            position,
            kind: PointerEventKind::Motion { time },
        }]
    }
    pub fn up(&mut self, id: i32, serial: u32, time: u32) -> Vec<Pointer<T>> {
        let Some(contact) = self.contacts.remove(&id) else {
            return Vec::new();
        };
        if self.primary != Some(id) {
            return Vec::new();
        }
        self.primary = None;
        vec![
            Pointer {
                target: contact.target,
                position: contact.position,
                kind: PointerEventKind::Release {
                    serial,
                    time,
                    button: BTN_LEFT,
                },
            },
            Pointer {
                target: contact.target,
                position: contact.position,
                kind: PointerEventKind::Leave { serial },
            },
        ]
    }
    /// Cancellation is a leave, never a release that could activate a button.
    pub fn cancel_id(&mut self, id: i32) -> Vec<Pointer<T>> {
        let Some(contact) = self.contacts.remove(&id) else {
            return Vec::new();
        };
        if self.primary != Some(id) {
            return Vec::new();
        }
        self.primary = None;
        vec![Pointer {
            target: contact.target,
            position: contact.position,
            kind: PointerEventKind::Leave { serial: 0 },
        }]
    }
    pub fn cancel_target(&mut self, target: T) -> Vec<Pointer<T>> {
        let primary = self
            .primary
            .and_then(|id| self.get(id).map(|c| (id, c)))
            .filter(|(_, c)| c.target == target);
        self.contacts.retain(|_, c| c.target != target);
        if let Some((_, contact)) = primary {
            self.primary = None;
            vec![Pointer {
                target,
                position: contact.position,
                kind: PointerEventKind::Leave { serial: 0 },
            }]
        } else {
            Vec::new()
        }
    }
    pub fn cancel(&mut self) -> Vec<Pointer<T>> {
        let actions = self
            .primary
            .and_then(|id| self.get(id))
            .map(|contact| Pointer {
                target: contact.target,
                position: contact.position,
                kind: PointerEventKind::Leave { serial: 0 },
            })
            .into_iter()
            .collect();
        self.contacts.clear();
        self.primary = None;
        actions
    }
}

/// One tool's tip and already-mapped logical barrel buttons. The tip and a
/// primary barrel share one effective primary hold, but remain separate sources.
struct ToolControl<T> {
    target: T,
    position: Option<(f64, f64)>,
    serial: u32,
    tip: bool,
    buttons: BTreeSet<u32>,
    suppressed: bool,
}
impl<T> ToolControl<T> {
    fn held(&self, button: u32) -> bool {
        self.buttons.contains(&button) || (button == BTN_LEFT && self.tip)
    }
    fn any(&self) -> bool {
        self.tip || !self.buttons.is_empty()
    }
}
pub struct ToolPointers<T> {
    tools: BTreeMap<i32, ToolControl<T>>,
    owner: Option<i32>,
}
impl<T> Default for ToolPointers<T> {
    fn default() -> Self {
        Self {
            tools: BTreeMap::new(),
            owner: None,
        }
    }
}
impl<T: Copy + Eq> ToolPointers<T> {
    pub fn proximity(&mut self, id: i32, target: T, position: Option<(f64, f64)>) {
        if self.tools.len() < 64 {
            self.tools.entry(id).or_insert(ToolControl {
                target,
                position: position.filter(|at| finite(*at)),
                serial: 0,
                tip: false,
                buttons: BTreeSet::new(),
                suppressed: false,
            });
        }
    }
    pub fn owns_pointer(&self) -> bool {
        self.owner.is_some()
    }
    pub fn owns(&self, id: i32) -> bool {
        self.owner == Some(id)
    }
    pub fn has_holds(&self, id: i32) -> bool {
        self.tools.get(&id).is_some_and(ToolControl::any)
    }
    pub fn position(&mut self, id: i32, at: (f64, f64)) {
        if finite(at) {
            if let Some(tool) = self.tools.get_mut(&id) {
                tool.position = Some(at);
            }
        }
    }
    pub fn motion(&mut self, id: i32, at: (f64, f64), time: u32) -> Vec<Pointer<T>> {
        if !finite(at) {
            return Vec::new();
        }
        let Some(tool) = self.tools.get_mut(&id) else {
            return Vec::new();
        };
        tool.position = Some(at);
        if self.owner != Some(id) {
            return Vec::new();
        }
        vec![Pointer {
            target: tool.target,
            position: at,
            kind: PointerEventKind::Motion { time },
        }]
    }
    pub fn tip(
        &mut self,
        id: i32,
        down: bool,
        serial: Option<u32>,
        time: u32,
        occupied: bool,
    ) -> Vec<Pointer<T>> {
        self.change(id, BTN_LEFT, down, serial, time, occupied, true)
    }
    pub fn button(
        &mut self,
        id: i32,
        button: u32,
        pressed: bool,
        serial: u32,
        time: u32,
        occupied: bool,
    ) -> Vec<Pointer<T>> {
        if !matches!(
            button,
            BTN_LEFT | BTN_RIGHT | BTN_MIDDLE | BTN_SIDE | BTN_EXTRA
        ) {
            return Vec::new();
        }
        self.change(id, button, pressed, Some(serial), time, occupied, false)
    }
    #[allow(clippy::too_many_arguments)]
    fn change(
        &mut self,
        id: i32,
        button: u32,
        pressed: bool,
        serial: Option<u32>,
        time: u32,
        occupied: bool,
        tip: bool,
    ) -> Vec<Pointer<T>> {
        let Some(tool) = self.tools.get_mut(&id) else {
            return Vec::new();
        };
        let before = tool.held(button);
        let any_before = tool.any();
        if tip {
            tool.tip = pressed;
        } else if pressed {
            tool.buttons.insert(button);
        } else {
            tool.buttons.remove(&button);
        }
        if let Some(serial) = serial {
            tool.serial = serial;
        }
        let after = tool.held(button);
        if before == after {
            return Vec::new();
        }
        if !any_before && after {
            tool.suppressed =
                occupied || self.owner.is_some_and(|owner| owner != id) || tool.position.is_none();
            if !tool.suppressed {
                self.owner = Some(id);
            }
        }
        if tool.suppressed || self.owner != Some(id) {
            if !tool.any() {
                tool.suppressed = false;
            }
            return Vec::new();
        }
        let position = tool
            .position
            .expect("an accepted tool press has a position");
        let mut actions = Vec::with_capacity(2);
        if !any_before {
            actions.push(Pointer {
                target: tool.target,
                position,
                kind: PointerEventKind::Enter {
                    serial: tool.serial,
                },
            });
        }
        actions.push(Pointer {
            target: tool.target,
            position,
            kind: if after {
                PointerEventKind::Press {
                    serial: tool.serial,
                    time,
                    button,
                }
            } else {
                PointerEventKind::Release {
                    serial: tool.serial,
                    time,
                    button,
                }
            },
        });
        if !tool.any() {
            self.owner = None;
            actions.push(Pointer {
                target: tool.target,
                position,
                kind: PointerEventKind::Leave {
                    serial: tool.serial,
                },
            });
        }
        actions
    }
    pub fn cancel_id(&mut self, id: i32) -> Vec<Pointer<T>> {
        let Some(tool) = self.tools.remove(&id) else {
            return Vec::new();
        };
        if self.owner != Some(id) {
            return Vec::new();
        }
        self.owner = None;
        tool.position
            .map(|position| Pointer {
                target: tool.target,
                position,
                kind: PointerEventKind::Leave {
                    serial: tool.serial,
                },
            })
            .into_iter()
            .collect()
    }
    pub fn cancel_target(&mut self, target: T) -> Vec<Pointer<T>> {
        let ids: Vec<_> = self
            .tools
            .iter()
            .filter_map(|(id, tool)| (tool.target == target).then_some(*id))
            .collect();
        ids.into_iter().flat_map(|id| self.cancel_id(id)).collect()
    }
}

fn finite(at: (f64, f64)) -> bool {
    at.0.is_finite() && at.1.is_finite()
}

#[cfg(test)]
mod tests;
