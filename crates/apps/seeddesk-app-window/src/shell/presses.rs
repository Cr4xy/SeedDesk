//! Because Take Over agents inject input indistinguishable from human presses, apps requiring
//! genuine user intent (e.g., mic recording) call Desk::ask_press_origin and act only once
//! Application::press_origin confirms the person pressed it.

use super::{Application, Desk, PointerEventKind, Proxy, Shell, Shown, WindowId};

/// The protocol edition that answers about presses.
const FIRST_EDITION: u32 = 9;

/// The most presses of one window waiting to be answered.
const MOST_ASKED: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PressId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressUnasked {
    /// Nothing the seat sent is being delivered: an app call or a screen
    /// reader acts, which is no press of anybody's hand.
    NotAPress,
    /// The desktop the window is on does not answer: it is not SeedDesk, or
    /// a SeedDesk from before it could.
    Unoffered(super::Unoffered),
}

/// What a test window says of the presses its app asks about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PressesAre {
    #[default]
    ThePersons,
    SomebodyElses,
    Unanswered,
    Unoffered,
}

impl PressesAre {
    pub(super) const fn answer(self) -> Option<bool> {
        match self {
            Self::ThePersons => Some(true),
            Self::SomebodyElses => Some(false),
            Self::Unanswered | Self::Unoffered => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Kept {
    pub(super) made_by: PressesAre,
    pub(super) asked: Vec<(WindowId, u32)>,
}

/// The serial of a press, and of nothing else a pointer does.
pub(super) const fn serial_of(kind: &PointerEventKind) -> Option<u32> {
    match kind {
        PointerEventKind::Press { serial, .. } => Some(*serial),
        _ => None,
    }
}

impl<A: Application> Desk<A> {
    /// Asks whether the currently delivered button/key/touch/pen press came from the person via
    /// Application::press_origin (nothing is granted until confirmed); errors with PressUnasked if
    /// no press is active or the desktop does not support it.
    pub fn ask_press_origin(&mut self, window: WindowId) -> Result<PressId, PressUnasked> {
        let serial = self.delivering.ok_or(PressUnasked::NotAPress)?;
        let made_by = self.kept_presses.made_by;
        let state = self.state_mut(window).ok_or(PressUnasked::NotAPress)?;
        match &state.shown {
            Shown::Surface(surface) => {
                let inspector = surface
                    .inspector
                    .as_ref()
                    .ok_or(PressUnasked::Unoffered(super::Unoffered::NotSeedDesk))?;
                if inspector.version() < FIRST_EDITION {
                    return Err(PressUnasked::Unoffered(super::Unoffered::OlderSeedDesk));
                }
                inspector.check_press(serial);
            }
            Shown::X11(_) => {
                return Err(PressUnasked::Unoffered(super::Unoffered::NotSeedDesk));
            }
            Shown::Kept(_) if made_by == PressesAre::Unoffered => {
                return Err(PressUnasked::Unoffered(super::Unoffered::OlderSeedDesk));
            }
            Shown::Kept(_) => {}
        }
        let press = PressId(serial);
        if state.presses_asked.len() == MOST_ASKED {
            state.presses_asked.remove(0);
        }
        state.presses_asked.push(press);
        if matches!(state.shown, Shown::Kept(_)) {
            self.kept_presses.asked.push((window, serial));
        }
        Ok(press)
    }
}

impl<A: Application> Shell<A> {
    /// The desktop said whether the press `serial` was the person's own. An
    /// answer nobody asked for is nothing.
    pub(super) fn press_answered(&mut self, window: WindowId, serial: u32, persons: bool) {
        let press = PressId(serial);
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        let Some(at) = state.presses_asked.iter().position(|held| *held == press) else {
            return;
        };
        state.presses_asked.remove(at);
        self.app
            .press_origin(&mut self.desk, window, press, persons);
        self.desk.redraw(window);
    }
}

#[cfg(test)]
#[path = "presses_tests.rs"]
mod tests;
