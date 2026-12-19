//! The pointer's playful effects as the broker plays them: falling asleep
//! when it is left alone, getting dizzy after a hard shake, and a comet's
//! tail behind fast motion.
//!
//! The generation declares whether and how the pointer falls asleep
//! ([`CursorSleep`]) and when a dizzy spell begins ([`CursorDizzy`]): the
//! broker plays the spell from the moment it first adopts it, with its
//! stars circling wherever the pointer really is, and whether fast motion
//! leaves a comet's tail ([`CursorComet`]), which the broker draws from the
//! positions the pointer really passed through. The idle clock is the broker's: every motion, press or
//! turn of the wheel it receives touches the pointer and wakes it at once,
//! without a round trip, and a timer draws the display holding it again when
//! it begins to fall asleep. The arithmetic is the core crate's
//! ([`seeddesk_core::cursor_fun`]); this keeps the pointer's state and hands
//! the swing ([`super::cursor_swing`]) and the particle drawing what a frame
//! needs.
//!
//! What it draws around the pointer are particles, so the session's switch
//! for screen effects, the lock screen and a credential prompt take them
//! away, and captures leave them out, exactly as a theme's particles.
use super::cursor_swing::Drowse;
use crate::desktop_protocol::{CursorComet, CursorDizzy, CursorSleep, Particle, ScenePlane};
use crate::model::Point;
use seeddesk_core::cursor_fun::{CometTail, PointerDizzy, PointerSleep};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::time::{Duration, Instant};
use tracing::error;

/// Appends playful pointer effect particles around `pointer` at `at` to `particles`. Draws nothing
/// when screen effects are off or over the lock screen or credential prompts.
pub(super) fn add_particles(
    wayland: &super::WaylandState,
    effects_disabled: bool,
    pointer: Point,
    at: Instant,
    particles: &mut Vec<Particle>,
) {
    if effects_disabled || wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive {
        return;
    }
    let hotspot = [pointer.x, pointer.y];
    let appearance = &wayland.desktop_appearance;
    let fun = &wayland.cursor_fun;
    fun.sleep
        .particles(at, appearance.cursor_sleep.as_ref(), hotspot, particles);
    fun.dizzy
        .particles(at, appearance.cursor_dizzy.as_ref(), hotspot, particles);
    fun.comet
        .particles(at, appearance.cursor_comet.as_ref(), hotspot, particles);
}

/// Returns playful pointer particles on `display` at `at` (empty if the pointer is elsewhere). The
/// render daemon omits these particles, so the broker must draw frames while they show
/// (`BrokerFrameReason::PointerEffects`).
pub(super) fn particles_on(
    wayland: &super::WaylandState,
    effects_disabled: bool,
    pointer: Point,
    display: crate::model::Rect,
    at: Instant,
) -> Vec<Particle> {
    let mut particles = Vec::new();
    if display.contains(pointer) {
        add_particles(wayland, effects_disabled, pointer, at, &mut particles);
    }
    particles
}

/// Whether the display holding the pointer owes the next frame for the
/// pointer's playful effects.
pub(super) fn moving(wayland: &super::WaylandState, effects_disabled: bool) -> bool {
    let now = crate::clock::behaviour();
    let appearance = &wayland.desktop_appearance;
    let fun = &wayland.cursor_fun;
    !effects_disabled
        && (appearance
            .cursor_sleep
            .as_ref()
            .is_some_and(|sleep| fun.sleep.moving(now, Some(sleep)))
            || fun.dizzy.moving(now, appearance.cursor_dizzy.as_ref())
            || fun.comet.moving(now, appearance.cursor_comet.as_ref()))
}

#[derive(Debug, Default)]
pub(super) struct CursorFunPlayer {
    pub(super) sleep: PointerSleep,
    pub(super) dizzy: PointerDizzy,
    pub(super) comet: CometTail,
    /// Sleep start time whose first frame was already requested, preventing repeated redraws while
    /// asleep.
    asked_for: Option<Instant>,
}

impl super::Runtime {
    fn declared_sleep(&self) -> Option<&CursorSleep> {
        self.wayland
            .desktop_appearance
            .cursor_sleep
            .as_ref()
            .filter(|_| !self.effects_disabled)
    }

    /// The pointer was moved, pressed or scrolled: whatever sleep it was in
    /// ends at once, and the display holding it draws it awake.
    pub(super) fn touch_cursor_fun(&mut self) {
        let now = crate::clock::behaviour();
        let sleep = self.declared_sleep().copied();
        if self.wayland.cursor_fun.sleep.touch(now, sleep.as_ref()) {
            let pointer = self.model.pointer();
            self.damage_outputs(|output| output.contains(pointer));
        }
    }

    pub(super) fn note_cursor_fun_motion(&mut self, position: Point) {
        let now = crate::clock::behaviour();
        let comet: Option<CursorComet> = self
            .wayland
            .desktop_appearance
            .cursor_comet
            .filter(|_| !self.effects_disabled);
        if self
            .wayland
            .cursor_fun
            .comet
            .note(now, [position.x, position.y], comet.as_ref())
        {
            self.damage_outputs(|output| output.contains(position));
        }
    }

    /// Where the comet's sparks are at `at`, in logical desktop pixels:
    /// what the Keimling pounces on.
    pub(super) fn cursor_comet_sparks(&self, at: Instant) -> Vec<[f64; 2]> {
        if self.effects_disabled || self.wayland.desktop_appearance.cursor_comet.is_none() {
            return Vec::new();
        }
        self.wayland
            .cursor_fun
            .comet
            .sparks(at)
            .into_iter()
            .map(|spark| spark.at)
            .collect()
    }

    /// How dizzy the pointer is at `at`, from 0 to 1: what the Keimling
    /// staggers by.
    pub(super) fn cursor_dizziness(&self, at: Instant) -> f64 {
        if self.effects_disabled {
            return 0.0;
        }
        let declared: Option<&CursorDizzy> = self.wayland.desktop_appearance.cursor_dizzy.as_ref();
        self.wayland.cursor_fun.dizzy.dizziness(at, declared)
    }

    pub(super) fn cursor_drowse(&self, at: Instant) -> Drowse {
        let Some(sleep) = self.declared_sleep() else {
            return Drowse::default();
        };
        let player = &self.wayland.cursor_fun.sleep;
        let sleepiness = player.sleepiness(at, Some(sleep));
        let tilt = f64::from(sleep.tilt_mrad) / 1000.0;
        Drowse {
            sleepiness,
            lean: sleepiness * tilt,
            sag: sleepiness * f64::from(sleep.sag_gravity),
            tilt: player.tilt_share(at, Some(sleep)) * tilt,
        }
    }

    /// The generation adopted a state: a pointer that may now fall asleep
    /// starts its idle clock, and the timer that notices it falling asleep
    /// is armed.
    pub(super) fn cursor_fun_adopted(&mut self) {
        let now = crate::clock::behaviour();
        let dizzy = self.wayland.desktop_appearance.cursor_dizzy;
        if self.wayland.cursor_fun.dizzy.adopt(dizzy.as_ref(), now) && !self.effects_disabled {
            let pointer = self.model.pointer();
            self.damage_outputs(|output| output.contains(pointer));
        }
        if self.wayland.desktop_appearance.cursor_sleep.is_none() {
            return;
        }
        self.wayland
            .cursor_fun
            .sleep
            .start(crate::clock::behaviour());
        self.arm_cursor_sleep();
    }

    /// How long until the timer should look again: until the pointer begins
    /// to fall asleep, or, once it has begun, its idle time again, by which
    /// a touch may have restarted the clock. None once nothing may sleep.
    fn cursor_sleep_due(&mut self) -> Option<Duration> {
        let sleep = *self.wayland.desktop_appearance.cursor_sleep.as_ref()?;
        let now = crate::clock::behaviour();
        let begins = self
            .wayland
            .cursor_fun
            .sleep
            .falls_asleep_at(Some(&sleep))?;
        if begins > now {
            return Some(begins - now);
        }
        if self.wayland.cursor_fun.asked_for != Some(begins) && !self.effects_disabled {
            // It begins to fall asleep now: its display draws it from here
            // on for as long as it moves.
            self.wayland.cursor_fun.asked_for = Some(begins);
            let pointer = self.model.pointer();
            self.damage_outputs(|output| output.contains(pointer));
            self.draw_damaged_outputs();
        }
        Some(Duration::from_millis(u64::from(sleep.after_ms)))
    }

    fn arm_cursor_sleep(&mut self) {
        if self.cursor_sleep_armed {
            return;
        }
        let Some(due) = self.cursor_sleep_due() else {
            return;
        };
        let armed = self
            .loop_handle
            .insert_source(Timer::from_duration(due), |_, _, runtime| {
                match runtime.cursor_sleep_due() {
                    Some(next) => TimeoutAction::ToDuration(next),
                    None => {
                        runtime.cursor_sleep_armed = false;
                        TimeoutAction::Drop
                    }
                }
            });
        match armed {
            Ok(_) => self.cursor_sleep_armed = true,
            Err(error) => error!(
                event = "cursor_sleep_timer_failed",
                %error,
                "the pointer cannot be woken to fall asleep until something else draws its \
                 display again"
            ),
        }
    }
}
