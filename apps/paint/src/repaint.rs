//! What of the window has to be painted again, kept until the shell is told: what only looks
//! different apart from what changed, because a change has the window described again to a screen
//! reader and a look has not.

use crate::geom::Rect;
use seeddesk_app_drawing::frames::Damage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Repaint {
    changed: Damage,
    looks: Damage,
}

impl Repaint {
    pub const WHOLE: Self = Self {
        changed: Damage::Everything,
        looks: Damage::Nothing,
    };

    /// Anything in the window may have changed.
    pub fn whole(&mut self) {
        *self = Self::WHOLE;
    }

    pub fn whole_if(&mut self, changed: bool) {
        if changed {
            self.whole();
        }
    }

    /// Something in `area`, in the window's logical pixels, changed.
    pub fn changed(&mut self, area: Rect) {
        self.changed = self.changed.with(Damage::area(area));
    }

    /// `area` looks different, and everything in the window is what it was.
    pub fn looks(&mut self, area: Rect) {
        self.looks = self.looks.with(Damage::area(area));
    }

    pub const fn is_whole(&self) -> bool {
        self.changed.is_everything()
    }

    /// What changed, and what only looks different, since this was last asked.
    pub fn take(&mut self) -> (Damage, Damage) {
        let taken = std::mem::take(self);
        (taken.changed, taken.looks)
    }
}
