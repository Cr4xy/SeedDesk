//! Native group selection. Window policy and remembered choices live in the
//! generation; this primitive only validates the resource it owns.
use super::*;
use smithay::input::keyboard::Layout;

impl WaylandState {
    pub(super) fn refresh_keyboard_group_count(&mut self) {
        let keyboard = self.keyboard.clone();
        self.desktop_keyboard.group_count = keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("keyboard state");
            // The map borrow does not escape its locked XKB context.
            unsafe { xkb.keymap() }.num_layouts()
        });
    }

    pub(super) fn set_keyboard_group(&mut self, window: u64, epoch: u64, group: u32) -> bool {
        // Modal art can be a regional indicator; admission follows the actual
        // protection declaration and native focus instead of its drawing plane.
        if self.focused_window != Some(window)
            || self.desktop_keyboard.epoch != epoch
            || self.input_access.local_only
            || self.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || self.desktop_appearance.lock_screen
            || self.desktop_power.lock_required
            || self.window_client_is_controlled(window)
            || !self.windows.iter().any(|candidate| {
                candidate.id == window && candidate.shell.alive() && candidate.presentation.shown
            })
            || !self
                .desktop_appearance
                .gpu_scene
                .accepts_window_input(window)
            || self.keyboard.current_focus().is_none()
        {
            return false;
        }
        let before_group = self.desktop_keyboard.group;
        let keyboard = self.keyboard.clone();
        let accepted = keyboard.with_xkb_state(self, |mut context| {
            let valid = {
                let xkb = context.xkb().lock().expect("keyboard state");
                // Validate the actual map, never a layout list supplied by policy.
                group < unsafe { xkb.keymap() }.num_layouts()
            };
            if valid {
                // Smithay keeps depressed/latched/locked modifier masks and
                // broadcasts the changed group to the focused native client.
                context.set_layout(Layout(group));
            }
            valid
        });
        if accepted {
            self.desktop_keyboard.group = keyboard.modifier_state().serialized.layout_effective;
            if self.desktop_keyboard.group != before_group {
                self.desktop_keyboard.epoch = self
                    .desktop_keyboard
                    .epoch
                    .checked_add(1)
                    .expect("keyboard lifetime exhausted");
            }
        }
        accepted && self.desktop_keyboard.group == group
    }
}
