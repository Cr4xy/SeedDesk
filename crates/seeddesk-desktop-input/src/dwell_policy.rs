//! Pure generation-owned dwell policy: caller supplies pointer facts/manual clock, schedules
//! deadline, and submits effects to the broker. Targets are retained control identity/revisions
//! (not focus or window bounds), cleared if unconfirmed, and never fall through to whatever later
//! occupies that spot.

use seeddesk_core::model::{Point, Rect};
use seeddesk_ui::accessibility::dwell::{
    DwellAction, DwellControl, DwellPhase, DwellSettings, DwellStatus,
};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DwellTarget {
    pub owner: u64,
    /// An incarnation, not a label, row position or diagnostic source name.
    pub identity: String,
    /// Changes when the control's meaning, availability or interaction map does.
    pub revision: u64,
    pub rectangle: Rect,
    pub operations: u32,
    pub control: seeddesk_ui::accessibility::pointer::PointerControl,
}

#[derive(Clone, Debug)]
pub struct DwellObservation {
    pub position: Point,
    /// Must only advance on real physical motion; synthetic and deadline wakeups must keep the
    /// previous value.
    pub motion_serial: u64,
    /// Input authority epoch (0 grants none); invalidated on focus, protection, device/keymap, or
    /// generation change.
    pub context: u64,
    pub target: Option<DwellTarget>,
    pub blocked: bool,
    /// Includes every real device's logical holds. An aid never takes one over.
    pub physical_hold: bool,
}

impl DwellObservation {
    fn target(&self) -> Option<&DwellTarget> {
        self.target.as_ref().filter(|target| {
            !self.blocked
                && !self.physical_hold
                && self.context != 0
                && self.motion_serial != 0
                && self.position.x.is_finite()
                && self.position.y.is_finite()
                && target.owner != 0
                && !target.identity.is_empty()
                && target.revision != 0
                && target.rectangle.width > 0
                && target.rectangle.height > 0
                && target
                    .rectangle
                    .x
                    .checked_add(target.rectangle.width)
                    .is_some()
                && target
                    .rectangle
                    .y
                    .checked_add(target.rectangle.height)
                    .is_some()
                && target.rectangle.contains(self.position)
        })
    }
}

/// A request identity belongs to this generation only. The adapter must clear
/// its broker namespace on generation retirement and report each admission's
/// result once through `complete`. The reducer never retries a submitted click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DwellEffect {
    Commit {
        gesture: u64,
        action: DwellAction,
        target: DwellTarget,
        context: u64,
        motion_serial: u64,
    },
    Drop {
        request: u64,
        gesture: u64,
        target: DwellTarget,
        context: u64,
        motion_serial: u64,
    },
    /// Retire only this aid's lease. This is cancellation, never an ordinary
    /// button release, successful drop, or release of a real device's hold.
    Cancel { gesture: u64 },
}

#[derive(Clone, Debug)]
struct Rest {
    target: DwellTarget,
    origin: Point,
    deadline: Duration,
}

#[derive(Clone, Debug)]
enum Phase {
    Move,
    Rest(Rest),
    Submitted {
        request: u64,
        gesture: u64,
        action: DwellAction,
        target: DwellTarget,
        holding: bool,
    },
    Drag {
        gesture: u64,
        rest: Option<Rest>,
    },
}

/// Transient holds and timers are not migrated across reloads; construct fresh with normalized
/// settings.
pub struct DwellPolicy {
    settings: DwellSettings,
    paused: bool,
    next_action: DwellAction,
    phase: Phase,
    origin: Option<Point>,
    context: u64,
    motion_serial: u64,
    available: bool,
    sequence: u64,
}

impl Default for DwellPolicy {
    fn default() -> Self {
        Self {
            settings: DwellSettings::default(),
            paused: false,
            next_action: DwellAction::default(),
            phase: Phase::Move,
            origin: None,
            context: 0,
            motion_serial: 0,
            available: false,
            sequence: 0,
        }
    }
}

impl DwellPolicy {
    pub fn enabled(&self) -> bool {
        self.settings.on
    }
    /// Preference changes invalidate elapsed dwell, rather than completing an
    /// old timer under new settings. Repeating the exact settings is a no-op.
    pub fn configure(
        &mut self,
        settings: DwellSettings,
        observation: &DwellObservation,
    ) -> Option<DwellEffect> {
        let settings = settings.normalized();
        if settings == self.settings {
            return None;
        }
        let effect = self.retire(observation);
        self.settings = settings;
        self.paused = false;
        self.next_action = DwellAction::PrimaryClick;
        effect
    }

    pub fn control(
        &mut self,
        control: DwellControl,
        observation: &DwellObservation,
    ) -> Option<DwellEffect> {
        if !self.settings.on {
            return None;
        }
        let effect = self.retire(observation);
        match control {
            DwellControl::Pause => self.paused = true,
            DwellControl::Resume => self.paused = false,
            DwellControl::Cancel => self.next_action = DwellAction::PrimaryClick,
            DwellControl::SelectAction { action } => self.next_action = action,
        }
        effect
    }

    /// Retire on protection, focus/device/map loss, provider disappearance,
    /// real input takeover or explicit cancellation. The broker independently
    /// retires its lease even if the generation dies before sending this.
    pub fn retire(&mut self, observation: &DwellObservation) -> Option<DwellEffect> {
        let effect = match self.phase {
            Phase::Submitted { gesture, .. } | Phase::Drag { gesture, .. } => {
                Some(DwellEffect::Cancel { gesture })
            }
            _ => None,
        };
        self.phase = Phase::Move;
        self.origin = finite_position(observation.position);
        self.context = observation.context;
        self.motion_serial = observation.motion_serial;
        self.available = observation.target().is_some();
        effect
    }

    /// Process a physical motion, a changed target/context, or the one due
    /// deadline. An unchanged observation cannot rearm after a click, a target
    /// replacement, pause, enable, cancellation or rejected admission.
    pub fn observe(
        &mut self,
        now: Duration,
        observation: &DwellObservation,
    ) -> Option<DwellEffect> {
        if !self.settings.on {
            return None;
        }
        if self.paused
            && !observation.target().is_some_and(|target| {
                target.control != seeddesk_ui::accessibility::pointer::PointerControl::Ordinary
            })
        {
            return self.retire(observation);
        }
        if self.context != observation.context
            || observation.motion_serial < self.motion_serial
            || observation.blocked
            || observation.physical_hold
            || finite_position(observation.position).is_none()
        {
            return self.retire(observation);
        }
        let moved = observation.motion_serial > self.motion_serial;
        self.motion_serial = observation.motion_serial;
        let Some(target) = observation.target() else {
            // Missing drop target suspends rest targeting without cancelling an admitted drag.
            self.available = false;
            if let Phase::Drag { rest, .. } = &mut self.phase {
                *rest = None;
                self.origin = Some(observation.position);
                return None;
            }
            return self.retire(observation);
        };
        // Aid controls force PrimaryClick even during one-shot actions so Cancel remains reachable.
        let controller =
            target.control != seeddesk_ui::accessibility::pointer::PointerControl::Ordinary;
        let next_action = if self.paused || controller {
            DwellAction::PrimaryClick
        } else {
            self.next_action
        };
        let operation = match next_action {
            DwellAction::PrimaryClick => seeddesk_ui::accessibility::pointer::POINTER_PRIMARY_CLICK,
            DwellAction::SecondaryClick => {
                seeddesk_ui::accessibility::pointer::POINTER_SECONDARY_CLICK
            }
            DwellAction::Drag => seeddesk_ui::accessibility::pointer::POINTER_DRAG,
        };
        if matches!(self.phase, Phase::Move | Phase::Rest(_)) && target.operations & operation == 0
        {
            self.available = false;
            self.phase = Phase::Move;
            self.origin = Some(observation.position);
            return None;
        }
        self.available = true;
        if self.origin.is_none() {
            self.origin = Some(observation.position);
            return None;
        }
        let tolerance = f64::from(self.settings.tolerance_px);
        let beyond = self
            .origin
            .is_some_and(|origin| outside(origin, observation.position, tolerance));
        let delay = Duration::from_millis(u64::from(self.settings.delay_ms));
        let new_rest = || Rest {
            target: target.clone(),
            origin: observation.position,
            deadline: now.saturating_add(delay),
        };
        match &mut self.phase {
            Phase::Move if moved && beyond => {
                self.phase = Phase::Rest(new_rest());
                self.origin = Some(observation.position);
            }
            Phase::Move => {}
            Phase::Rest(rest) => {
                if rest.target != *target {
                    self.phase = if moved && beyond {
                        Phase::Rest(new_rest())
                    } else {
                        Phase::Move
                    };
                    self.origin = Some(observation.position);
                } else if moved && outside(rest.origin, observation.position, tolerance) {
                    *rest = new_rest();
                } else if now >= rest.deadline {
                    // Exhausted identity space disables admission rather than
                    // ever reusing an earlier request in this generation.
                    let Some(gesture) = self.sequence.checked_add(1) else {
                        self.phase = Phase::Move;
                        self.origin = Some(observation.position);
                        return None;
                    };
                    self.sequence = gesture;
                    let action = next_action;
                    self.next_action = DwellAction::PrimaryClick;
                    self.phase = Phase::Submitted {
                        request: gesture,
                        gesture,
                        action,
                        target: target.clone(),
                        holding: false,
                    };
                    self.origin = Some(observation.position);
                    return Some(DwellEffect::Commit {
                        gesture,
                        action,
                        target: target.clone(),
                        context: observation.context,
                        motion_serial: observation.motion_serial,
                    });
                }
            }
            Phase::Submitted {
                target: pending, ..
            } if *pending != *target || (moved && beyond) => {
                return self.retire(observation);
            }
            Phase::Submitted { .. } => {}
            Phase::Drag { gesture, rest } => {
                if let Some(waiting) = rest {
                    if waiting.target != *target {
                        *rest = if moved && beyond {
                            Some(new_rest())
                        } else {
                            None
                        };
                        self.origin = Some(observation.position);
                    } else if moved && outside(waiting.origin, observation.position, tolerance) {
                        *waiting = new_rest();
                    } else if now >= waiting.deadline {
                        let gesture = *gesture;
                        let Some(request) = self.sequence.checked_add(1) else {
                            return self.retire(observation);
                        };
                        self.sequence = request;
                        self.phase = Phase::Submitted {
                            request,
                            gesture,
                            action: DwellAction::PrimaryClick,
                            target: target.clone(),
                            holding: true,
                        };
                        self.origin = Some(observation.position);
                        return Some(DwellEffect::Drop {
                            request,
                            gesture,
                            target: target.clone(),
                            context: observation.context,
                            motion_serial: observation.motion_serial,
                        });
                    }
                } else if moved && beyond {
                    *rest = Some(new_rest());
                }
            }
        }
        None
    }

    /// Only the matching request can establish a held drag. A late answer to
    /// something already cancelled or superseded grants no policy authority.
    pub fn complete(&mut self, request: u64, accepted: bool) -> Option<DwellEffect> {
        let Phase::Submitted {
            request: pending,
            gesture,
            action,
            holding,
            ..
        } = self.phase
        else {
            return None;
        };
        if pending != request {
            return None;
        }
        self.phase = if accepted && action == DwellAction::Drag {
            Phase::Drag {
                gesture,
                rest: None,
            }
        } else {
            Phase::Move
        };
        (!accepted && holding).then_some(DwellEffect::Cancel { gesture })
    }

    /// One event deadline, no periodic countdown or idle wake source.
    pub fn deadline(&self) -> Option<Duration> {
        if !self.settings.on {
            return None;
        }
        match &self.phase {
            Phase::Rest(rest)
            | Phase::Drag {
                rest: Some(rest), ..
            } => Some(rest.deadline),
            _ => None,
        }
    }

    pub fn status(&self, now: Duration) -> DwellStatus {
        let phase = if !self.settings.on {
            DwellPhase::Off
        } else if self.paused {
            DwellPhase::Paused
        } else {
            match self.phase {
                Phase::Submitted { .. } => DwellPhase::AwaitingInput,
                Phase::Drag { .. } => DwellPhase::Dragging,
                _ if !self.available => DwellPhase::Unavailable,
                Phase::Move => DwellPhase::MoveToArm,
                Phase::Rest(_) => DwellPhase::Timing,
            }
        };
        DwellStatus {
            paused: self.settings.on && self.paused,
            phase,
            next_action: self.next_action,
            remaining_ms: self.deadline().map_or(0, |deadline| {
                u32::try_from(deadline.saturating_sub(now).as_millis()).unwrap_or(u32::MAX)
            }),
        }
    }
}

fn finite_position(point: Point) -> Option<Point> {
    (point.x.is_finite() && point.y.is_finite()).then_some(point)
}

fn outside(a: Point, b: Point, radius: f64) -> bool {
    (a.x - b.x).hypot(a.y - b.y) > radius
}

#[cfg(test)]
#[path = "dwell_policy_tests.rs"]
mod tests;
