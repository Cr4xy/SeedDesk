//! Pairs frame and screen-reader description dirty flags privately so callers must distinguish
//! content changes (`change`) from look-only repaints (`look`), avoiding costly re-descriptions on
//! hover.
//! The two settle independently so drawing a frame never clears an undelivered description and vice
//! versa.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Due {
    frame: bool,
    described: bool,
}

impl Due {
    pub(super) const CHANGED: Self = Self {
        frame: true,
        described: true,
    };

    pub(super) fn change(&mut self) {
        *self = Self::CHANGED;
    }

    /// The window looks different and is otherwise what it was: it is drawn
    /// again. A change asked for before or after this one is still described.
    pub(super) fn look(&mut self) {
        self.frame = true;
    }

    /// The frame could not be drawn yet and must be tried again. Leaves
    /// whether a description is owed untouched.
    pub(super) fn retry_frame(&mut self) {
        self.frame = true;
    }

    pub(super) fn settle_description(&mut self) {
        self.described = false;
    }

    pub(super) fn settle_frame(&mut self) {
        self.frame = false;
    }

    pub(super) fn frame(self) -> bool {
        self.frame
    }

    /// Whether the window carries a change a screen reader has not yet been
    /// told about.
    pub(super) fn described(self) -> bool {
        self.described
    }
}

#[cfg(test)]
mod tests {
    use super::Due;

    #[test]
    fn a_look_owes_a_frame_and_no_description() {
        let mut due = Due::default();
        due.look();
        assert!(due.frame() && !due.described());
    }

    #[test]
    fn a_change_is_described_whichever_side_of_a_look_it_came() {
        let mut before = Due::default();
        before.change();
        before.look();
        assert!(before.frame() && before.described());

        let mut after = Due::default();
        after.look();
        after.change();
        assert!(after.frame() && after.described());
    }

    #[test]
    fn describing_clears_only_the_description_and_a_later_change_rearms_it() {
        let mut due = Due::CHANGED;
        due.settle_description();
        assert!(due.frame() && !due.described());

        due.look();
        assert!(due.frame() && !due.described());

        due.change();
        assert!(due.frame() && due.described());
    }

    #[test]
    fn a_drawn_frame_settles_only_the_frame() {
        let mut due = Due::CHANGED;
        due.settle_frame();
        assert!(!due.frame() && due.described());

        due.settle_description();
        assert!(!due.frame() && !due.described());
    }

    #[test]
    fn retrying_a_frame_does_not_ask_for_another_description() {
        let mut due = Due::CHANGED;
        due.settle_description();
        due.settle_frame();
        due.retry_frame();
        assert!(due.frame() && !due.described());
    }
}
