//! The pages shown before this one, and those left by going back.

use crate::page::PageId;

/// How many pages back the window remembers; the oldest is forgotten beyond it.
pub const KEPT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Back,
    Forward,
}

#[derive(Default)]
pub struct History {
    back: Vec<PageId>,
    forward: Vec<PageId>,
    /// A step along the history that has not shown its page yet: the page being left may first
    /// ask about unsaved changes.
    step: Option<Way>,
}

impl History {
    fn pages(&self, way: Way) -> &[PageId] {
        match way {
            Way::Back => &self.back,
            Way::Forward => &self.forward,
        }
    }

    pub fn reaches(&self, way: Way) -> bool {
        !self.pages(way).is_empty()
    }

    /// Start a step, answering the page it leads to.
    pub fn begin(&mut self, way: Way) -> Option<PageId> {
        let page = self.pages(way).last().copied()?;
        self.step = Some(way);
        Some(page)
    }

    /// The step under way leads nowhere after all.
    pub fn stay(&mut self) {
        self.step = None;
    }

    /// The window went from one page to another, along the history or elsewhere. Going elsewhere
    /// leaves nothing to go forward to.
    pub fn went(&mut self, from: PageId, to: PageId) {
        let step = self
            .step
            .take()
            .filter(|way| self.pages(*way).last() == Some(&to));
        match step {
            Some(Way::Back) => {
                self.back.pop();
                self.forward.push(from);
            }
            Some(Way::Forward) => {
                self.forward.pop();
                self.back.push(from);
            }
            None => {
                self.forward.clear();
                if from != to {
                    self.back.push(from);
                }
            }
        }
        if self.back.len() > KEPT {
            self.back.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{History, PageId, Way, KEPT};

    /// What the window does for one step: begin it, go there.
    fn step(history: &mut History, way: Way, at: &mut PageId) {
        let to = history.begin(way).expect("there is a page that way");
        history.went(*at, to);
        *at = to;
    }

    #[test]
    fn back_and_forward_walk_the_same_pages_and_going_elsewhere_ends_the_way_forward() {
        let mut history = History::default();
        assert!(!history.reaches(Way::Back) && !history.reaches(Way::Forward));
        assert_eq!(history.begin(Way::Back), None);
        let mut at = PageId::Appearance;
        for to in [PageId::Sound, PageId::Network] {
            history.went(at, to);
            at = to;
        }
        step(&mut history, Way::Back, &mut at);
        step(&mut history, Way::Back, &mut at);
        assert_eq!(at, PageId::Appearance);
        assert!(!history.reaches(Way::Back));
        step(&mut history, Way::Forward, &mut at);
        assert_eq!(at, PageId::Sound);
        history.went(at, PageId::Fun);
        assert!(!history.reaches(Way::Forward));
        assert_eq!(history.begin(Way::Back), Some(PageId::Sound));
    }

    #[test]
    fn a_step_that_was_called_off_is_no_part_of_the_next_move() {
        let mut history = History::default();
        history.went(PageId::Appearance, PageId::Sound);
        assert_eq!(history.begin(Way::Back), Some(PageId::Appearance));
        history.stay();
        history.went(PageId::Sound, PageId::Appearance);
        assert_eq!(history.begin(Way::Back), Some(PageId::Sound));
    }

    #[test]
    fn the_oldest_pages_are_forgotten() {
        let mut history = History::default();
        for _ in 0..KEPT {
            history.went(PageId::Appearance, PageId::Sound);
            history.went(PageId::Sound, PageId::Appearance);
        }
        let mut at = PageId::Appearance;
        for _ in 0..KEPT {
            step(&mut history, Way::Back, &mut at);
        }
        assert!(!history.reaches(Way::Back));
    }
}
