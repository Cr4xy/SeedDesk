//! One display's adaptive sync (variable refresh rate) under the person's
//! choice in display settings.
//!
//! The broker only engages it while the display is immersive — one window
//! covering it whole is fullscreen or declares game or video content — and
//! only on a connector Smithay reports can switch it without a modeset, so a
//! window going fullscreen never blanks the screen. A change is adopted only
//! after a test commit accepts it. A refused enable is remembered until the
//! display's mode, its configuration or the session's hardware state changes,
//! so a display that cannot do it is not asked again on every frame.
//!
//! Mirrors and displays being mirrored keep a fixed refresh rate: one picture
//! shown on two panels cannot follow either panel's own cadence.

use crate::desktop_protocol::{DisplayAdaptiveSync, DisplayAdaptiveSyncState};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) struct AdaptiveSync {
    preference: DisplayAdaptiveSync,
    /// The value last adopted through the DRM surface. `None` until the first
    /// frame decides it, and again after anything that may have reset the
    /// hardware's own value, such as resuming the session.
    applied: Option<bool>,
    refused: bool,
}

impl AdaptiveSync {
    pub(in crate::compositor) fn preference(&self) -> DisplayAdaptiveSync {
        self.preference
    }

    /// Adopts the person's accepted choice. Choosing again clears a refusal,
    /// since the person is asking for another attempt.
    pub(in crate::compositor) fn set_preference(&mut self, preference: DisplayAdaptiveSync) {
        if self.preference != preference {
            self.preference = preference;
            self.refused = false;
        }
    }

    /// Forget what the hardware holds and any refusal: the mode changed or
    /// the session resumed, so the next frame decides again.
    pub(in crate::compositor) fn reset(&mut self) {
        self.applied = None;
        self.refused = false;
    }

    pub(in crate::compositor) fn wanted(
        &self,
        advertised: bool,
        independent: bool,
        immersive: bool,
    ) -> bool {
        self.preference == DisplayAdaptiveSync::Fullscreen
            && advertised
            && independent
            && immersive
            && !self.refused
    }

    pub(in crate::compositor) fn change(&self, wanted: bool) -> Option<bool> {
        (self.applied != Some(wanted)).then_some(wanted)
    }

    pub(in crate::compositor) fn adopted(&mut self, value: bool) {
        self.applied = Some(value);
    }

    /// A test commit refused enabling it; the display keeps a fixed rate.
    pub(in crate::compositor) fn refused(&mut self) {
        self.refused = true;
        self.applied = Some(false);
    }

    pub(in crate::compositor) fn active(&self) -> bool {
        self.applied == Some(true)
    }

    pub(in crate::compositor) fn state(&self) -> DisplayAdaptiveSyncState {
        if self.refused {
            DisplayAdaptiveSyncState::Refused
        } else if self.active() {
            DisplayAdaptiveSyncState::Active
        } else {
            DisplayAdaptiveSyncState::Inactive
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen() -> AdaptiveSync {
        let mut sync = AdaptiveSync::default();
        sync.set_preference(DisplayAdaptiveSync::Fullscreen);
        sync
    }

    #[test]
    fn it_engages_only_for_an_immersive_independent_advertised_display() {
        let sync = chosen();
        assert!(sync.wanted(true, true, true));
        assert!(!sync.wanted(false, true, true), "not advertised");
        assert!(!sync.wanted(true, false, true), "mirrored");
        assert!(!sync.wanted(true, true, false), "nothing fullscreen");
        assert!(!AdaptiveSync::default().wanted(true, true, true), "off");
    }

    #[test]
    fn the_first_frame_states_the_value_and_later_frames_only_changes() {
        let mut sync = chosen();
        assert_eq!(sync.change(false), Some(false));
        sync.adopted(false);
        assert_eq!(sync.change(false), None);
        assert_eq!(sync.change(true), Some(true));
        sync.adopted(true);
        assert_eq!(sync.state(), DisplayAdaptiveSyncState::Active);
        sync.reset();
        assert_eq!(sync.change(true), Some(true), "resume restates it");
    }

    #[test]
    fn a_refusal_holds_until_the_choice_or_the_display_changes() {
        let mut sync = chosen();
        sync.refused();
        assert_eq!(sync.state(), DisplayAdaptiveSyncState::Refused);
        assert!(!sync.wanted(true, true, true));
        assert_eq!(sync.change(false), None);

        sync.set_preference(DisplayAdaptiveSync::Fullscreen);
        assert!(!sync.wanted(true, true, true), "the same choice again");
        sync.set_preference(DisplayAdaptiveSync::Off);
        sync.set_preference(DisplayAdaptiveSync::Fullscreen);
        assert!(sync.wanted(true, true, true));

        sync.refused();
        sync.reset();
        assert!(sync.wanted(true, true, true));
        assert_eq!(sync.state(), DisplayAdaptiveSyncState::Inactive);
    }

    /// The broker's frame decision for one display, `accepts` being the
    /// driver's answer to the test commit.
    fn frame(sync: &mut AdaptiveSync, advertised: bool, immersive: bool, accepts: bool) -> bool {
        if let Some(value) = sync.change(sync.wanted(advertised, true, immersive)) {
            if accepts || !value {
                sync.adopted(value);
            } else {
                sync.refused();
            }
        }
        sync.active()
    }

    #[test]
    fn a_connector_that_needs_a_modeset_never_engages_and_is_never_called_refused() {
        let mut sync = chosen();
        for immersive in [false, true, true, false, true] {
            assert!(!frame(&mut sync, false, immersive, true));
            assert_eq!(sync.state(), DisplayAdaptiveSyncState::Inactive);
        }
    }

    #[test]
    fn one_displays_refusal_leaves_its_neighbour_adaptive_until_the_session_resumes() {
        let (mut fast, mut slow) = (chosen(), chosen());
        for _ in 0..3 {
            assert!(frame(&mut fast, true, true, true));
            assert!(!frame(&mut slow, true, true, false));
        }
        assert_eq!(slow.state(), DisplayAdaptiveSyncState::Refused);
        // Leaving fullscreen turns it off, and coming back on again.
        assert!(!frame(&mut fast, true, false, true));
        assert!(frame(&mut fast, true, true, true));
        // The refused display is not asked again, even if it would accept.
        assert!(!frame(&mut slow, true, true, true));

        for sync in [&mut fast, &mut slow] {
            sync.reset();
            assert!(!sync.active());
            assert_eq!(sync.preference(), DisplayAdaptiveSync::Fullscreen);
            assert!(frame(sync, true, true, true), "asked again after resume");
        }
    }
}
