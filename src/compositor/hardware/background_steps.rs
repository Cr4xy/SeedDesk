//! Stepping the desktop's background program (`GpuScene.background_program`,
//! desktop API 163).
//!
//! A moving background asks for no frame at every refresh. One timer on the
//! broker's loop wakes at each of its step boundaries and damages only the
//! displays whose background has not drawn that step yet; each of those then
//! composes a frame in which the background's quad, under its one identity,
//! is the only thing changed, so a display whose windows cover the desktop
//! composes to nothing. The timer drops itself while effects are turned off
//! for the session, while an exclusive plane — the lock screen — hides the
//! desktop, and once the background stands still; adopting a moving one
//! arms it again.

use super::*;
use crate::desktop_protocol::BackgroundProgram;

impl Runtime {
    pub(super) fn stepping_background(&self) -> Option<&BackgroundProgram> {
        if self.effects_disabled
            || self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
        {
            return None;
        }
        self.wayland
            .desktop_appearance
            .gpu_scene
            .background_program
            .as_ref()
            .filter(|program| program.moves())
    }

    pub(super) fn damage_stepped_backgrounds(&mut self) -> bool {
        let Some(program) = self.stepping_background().cloned() else {
            return false;
        };
        let now = crate::clock::drawing_monotonic();
        let mut stepped = false;
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                if surface.background_layer.owes_step(&program, now) {
                    surface.flip.damaged();
                    stepped = true;
                }
            }
        }
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            if surface.background_layer.owes_step(&program, now) {
                surface.flip.damaged();
                stepped = true;
            }
        }
        stepped
    }

    pub(super) fn arm_background_steps(&mut self) {
        if self.background_steps_armed {
            return;
        }
        let Some(due) = self
            .stepping_background()
            .and_then(|program| program.until_next_step(crate::clock::drawing_monotonic()))
        else {
            return;
        };
        let armed =
            self.loop_handle
                .insert_source(Timer::from_duration(due), |_, _, runtime| {
                    if runtime.damage_stepped_backgrounds() {
                        runtime.draw_damaged_outputs();
                    }
                    match runtime.stepping_background().and_then(|program| {
                        program.until_next_step(crate::clock::drawing_monotonic())
                    }) {
                        Some(next) => TimeoutAction::ToDuration(next),
                        None => {
                            runtime.background_steps_armed = false;
                            TimeoutAction::Drop
                        }
                    }
                });
        match armed {
            Ok(_) => self.background_steps_armed = true,
            Err(error) => error!(
                event = "background_step_timer_failed",
                %error,
                "the desktop's moving background stands still until something else repaints \
                 the desktop"
            ),
        }
    }
}
