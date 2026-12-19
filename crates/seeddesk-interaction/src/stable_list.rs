//! Keep a live list still while hovered or pressed; the latest background update applies
//! immediately when both end (no settling timer). A press captures item identity and action at
//! press time, independent of row number.

#[derive(Debug)]
pub struct StableList<Update, Press = ()> {
    pending: Option<Update>,
    over: bool,
    hover_protection: bool,
    held: bool,
    press: Option<Press>,
}

impl<U, P> Default for StableList<U, P> {
    fn default() -> Self {
        Self {
            pending: None,
            over: false,
            hover_protection: true,
            held: false,
            press: None,
        }
    }
}

impl<U, P> StableList<U, P> {
    /// Results requested by the person's typing update even under a resting
    /// pointer. Only a held press defers them, until its identity is resolved.
    pub fn press_only() -> Self {
        Self {
            hover_protection: false,
            ..Self::default()
        }
    }

    pub fn offer(&mut self, update: U) -> Option<U> {
        self.pending = Some(update);
        self.take_ready()
    }

    pub fn pointer(&mut self, over: bool) -> Option<U> {
        self.over = self.hover_protection && over;
        self.take_ready()
    }

    pub fn press(&mut self, identity: P) {
        self.held = true;
        self.press = Some(identity);
    }

    /// Resolve the captured action before applying deferred observations.
    pub fn release(&mut self) -> Option<P> {
        self.held = false;
        self.press.take()
    }

    pub fn protected(&self) -> bool {
        self.over || self.held
    }

    /// Allows independent background observations to be combined losslessly.
    pub fn pending_mut(&mut self) -> Option<&mut U> {
        self.pending.as_mut()
    }

    pub fn pending(&self) -> Option<&U> {
        self.pending.as_ref()
    }

    pub fn take_ready(&mut self) -> Option<U> {
        if self.protected() {
            None
        } else {
            self.pending.take()
        }
    }

    /// A failed newer read invalidates an observation awaiting display,
    /// without changing hover protection or the captured press.
    pub fn discard_pending(&mut self) {
        self.pending = None;
    }

    /// Explicit navigation cancels observations belonging to the old list.
    pub fn reset(&mut self) {
        *self = Self {
            hover_protection: self.hover_protection,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::StableList;

    #[test]
    fn typed_results_ignore_hover_and_apply_only_the_newest_after_press() {
        let mut list = StableList::press_only();
        assert!(list.pointer(true).is_none());
        assert!(!list.protected());
        assert_eq!(list.offer("English"), Some("English"));
        list.press("English layout");
        assert!(list.offer("French").is_none());
        assert!(list.offer("German").is_none());
        assert!(list.pointer(false).is_none());
        assert!(list.pointer(true).is_none());
        assert_eq!(list.release(), Some("English layout"));
        assert_eq!(list.take_ready(), Some("German"));
        assert_eq!(list.offer("Spanish"), Some("Spanish"));
        list.press("Spanish layout");
        list.offer("Italian");
        list.reset();
        assert_eq!(list.release(), None);
        assert_eq!(list.take_ready(), None);
        list.pointer(true);
        assert_eq!(list.offer("Dutch"), Some("Dutch"), "reset keeps this mode");
    }

    #[test]
    fn hover_and_a_held_press_keep_positions_and_the_original_action() {
        let mut list = StableList::default();
        let mut shown = vec!["alpha", "beta"];
        assert!(list.pointer(true).is_none());
        list.press(("alpha", "connect"));
        assert!(list.offer(vec!["beta", "alpha"]).is_none());
        assert!(
            list.pointer(false).is_none(),
            "a held press still protects it"
        );
        assert_eq!(list.release(), Some(("alpha", "connect")));
        assert_eq!(shown, ["alpha", "beta"]);
        shown = list.take_ready().unwrap();
        assert_eq!(shown, ["beta", "alpha"]);
    }

    #[test]
    fn release_over_the_list_keeps_it_still_until_the_pointer_leaves() {
        let mut list = StableList::<Vec<u32>, u32>::default();
        list.pointer(true);
        list.press(7);
        list.offer(vec![2, 1]);
        list.offer(vec![3, 2, 1]);
        assert_eq!(list.release(), Some(7));
        assert!(list.take_ready().is_none());
        assert_eq!(list.pointer(false), Some(vec![3, 2, 1]));
        assert_eq!(list.offer(vec![1]), Some(vec![1]), "no settling delay");
    }
}
