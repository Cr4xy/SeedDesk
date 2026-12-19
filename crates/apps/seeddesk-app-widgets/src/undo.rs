//! Shared undo/redo history supporting whole-state snapshots or reversible deltas.
//! Keeps the newest step regardless of byte budget, folds typing runs, preserves `Refused` steps
//! for retry, drops `Gone` steps, and standardizes status phrasing.

use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

impl Direction {
    /// Formats the status phrase ("Undone" or "Undone: <what>" / "Done again...") with no trailing
    /// period.
    /// The caller's status line supplies closing punctuation.
    pub fn said(self, what: Option<&str>) -> String {
        let done = match self {
            Self::Undo => "Undone",
            Self::Redo => "Done again",
        };
        match what {
            Some(what) => format!("{done}: {what}"),
            None => done.to_owned(),
        }
    }

    pub const fn nothing(self) -> &'static str {
        match self {
            Self::Undo => "There is nothing left to undo",
            Self::Redo => "There is nothing to do again",
        }
    }
}

#[derive(Debug)]
pub enum Applied<S> {
    /// It was carried out, and this is the step that goes back the other
    /// way: the state it replaced, or the change that reverses it.
    Done(S),
    /// It could not be carried out now. It stays where it was, to be tried
    /// again once whatever refused it has cleared; the window says why.
    Refused(S),
    /// It no longer describes anything, because what it was about has gone.
    /// It is dropped, and the window may take the one before it instead
    /// rather than have the key appear to do nothing.
    Gone,
}

/// One step taken off the history to be applied, which goes back with
/// [`History::applied`]. Dropping it drops the step, as [`Applied::Gone`]
/// does.
#[must_use = "a step taken off the history goes back with `History::applied`"]
#[derive(Debug)]
pub struct Turn {
    direction: Direction,
    what: Option<String>,
}

impl Turn {
    pub const fn direction(&self) -> Direction {
        self.direction
    }

    pub fn what(&self) -> Option<&str> {
        self.what.as_deref()
    }

    pub fn said(&self) -> String {
        self.direction.said(self.what())
    }
}

#[derive(Clone, Debug)]
struct Entry<S> {
    step: S,
    what: Option<String>,
    /// What the step weighed when it was kept, so that dropping it gives
    /// back exactly what keeping it cost.
    bytes: usize,
}

#[derive(Debug)]
struct Budget<S> {
    bytes: usize,
    weigh: fn(&S) -> usize,
}

// Written out because a derived copy would ask the same of every step.
impl<S> Clone for Budget<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Budget<S> {}

#[derive(Clone, Debug)]
pub struct History<S> {
    undo: VecDeque<Entry<S>>,
    redo: Vec<Entry<S>>,
    steps: usize,
    budget: Option<Budget<S>>,
    /// What the steps that can be taken back weigh together.
    held: usize,
    /// Whether the newest step is a run of typing the next keystroke may
    /// join.
    typing: bool,
}

impl<S> History<S> {
    pub const fn new(steps: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            steps,
            budget: None,
            held: 0,
            typing: false,
        }
    }

    /// Keep at most `bytes` across the steps that can be taken back, as
    /// `weigh` measures each one, for a window whose steps are large: a whole
    /// picture, a whole text. The newest step is kept whatever it weighs.
    #[must_use]
    pub const fn with_bytes(mut self, bytes: usize, weigh: fn(&S) -> usize) -> Self {
        self.budget = Some(Budget { bytes, weigh });
        self
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_steps(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_steps(&self) -> usize {
        self.redo.len()
    }

    /// What the steps that can be taken back weigh together, which is zero
    /// for a history kept without [`History::with_bytes`].
    pub const fn bytes(&self) -> usize {
        self.held
    }

    pub fn record(&mut self, step: S) {
        self.keep(step, None);
    }

    /// Records a step under a name; `what` should be a noun phrase because it formats as "Undone:
    /// <what>".
    pub fn record_as(&mut self, step: S, what: impl Into<String>) {
        self.keep(step, Some(what.into()));
    }

    /// Folds a keystroke into the current typing run via `join`: return `Ok(())` if folded (or
    /// keeping the pre-run snapshot), or `Err(step)` to start a new run.
    /// Non-typing steps, undo/redo, and `History::end_typing` end the run.
    pub fn record_typing(&mut self, mut step: S, join: impl FnOnce(&mut S, S) -> Result<(), S>) {
        if self.typing {
            if let Some(newest) = self.undo.back_mut() {
                match join(&mut newest.step, step) {
                    Ok(()) => {
                        self.redo.clear();
                        let bytes = self.budget.map_or(0, |budget| (budget.weigh)(&newest.step));
                        self.held = self.held - newest.bytes + bytes;
                        newest.bytes = bytes;
                        self.trim();
                        return;
                    }
                    Err(separate) => step = separate,
                }
            }
        }
        self.keep(step, None);
        self.typing = true;
    }

    /// End a run of typing, so the next keystroke begins a step of its own.
    /// Moving the caret, or leaving the line typed into, is what does that.
    pub fn end_typing(&mut self) {
        self.typing = false;
    }

    pub fn retained(&self) -> impl Iterator<Item = &S> {
        self.undo
            .iter()
            .chain(self.redo.iter())
            .map(|entry| &entry.step)
    }

    pub fn newest(&self) -> Option<&S> {
        self.undo.back().map(|entry| &entry.step)
    }

    /// Take back the step just kept without undoing it, for something given
    /// up before it was finished or that turned out to change nothing: what
    /// it held is handed back, and nothing is left to do again.
    pub fn retract(&mut self) -> Option<S> {
        self.typing = false;
        let entry = self.undo.pop_back()?;
        self.held -= entry.bytes;
        Some(entry.step)
    }

    /// Take the next step off to apply it, undoing or doing again; hand back
    /// what became of it with [`History::applied`].
    pub fn take(&mut self, direction: Direction) -> Option<(S, Turn)> {
        self.typing = false;
        let entry = match direction {
            Direction::Undo => {
                let entry = self.undo.pop_back()?;
                self.held -= entry.bytes;
                entry
            }
            Direction::Redo => self.redo.pop()?,
        };
        let turn = Turn {
            direction,
            what: entry.what,
        };
        Some((entry.step, turn))
    }

    pub fn applied(&mut self, turn: Turn, applied: Applied<S>) {
        let Turn { direction, what } = turn;
        match (applied, direction) {
            (Applied::Done(back), Direction::Undo) => {
                let bytes = self.weigh(&back);
                self.redo.push(Entry {
                    step: back,
                    what,
                    bytes,
                });
            }
            (Applied::Done(back), Direction::Redo) => self.push_undo(back, what),
            (Applied::Refused(step), Direction::Undo) => {
                let bytes = self.weigh(&step);
                self.held += bytes;
                self.undo.push_back(Entry { step, what, bytes });
            }
            (Applied::Refused(step), Direction::Redo) => {
                let bytes = self.weigh(&step);
                self.redo.push(Entry { step, what, bytes });
            }
            (Applied::Gone, _) => {}
        }
    }

    /// Step back to the state before the newest step, keeping `now` — the
    /// state being left — to come back to. For a window whose steps are whole
    /// copies of what it edits.
    pub fn undo_to(&mut self, now: S) -> Option<S> {
        let (previous, turn) = self.take(Direction::Undo)?;
        self.applied(turn, Applied::Done(now));
        Some(previous)
    }

    /// Step forward again to the state an undo left, keeping `now` to go back
    /// to.
    pub fn redo_to(&mut self, now: S) -> Option<S> {
        let (next, turn) = self.take(Direction::Redo)?;
        self.applied(turn, Applied::Done(now));
        Some(next)
    }

    pub fn forget(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.held = 0;
        self.typing = false;
    }

    /// Clean each retained value while it is still owned by the history,
    /// then forget it. Both Undo and Redo values receive the cleanup.
    pub fn forget_with(&mut self, mut cleanup: impl FnMut(&mut S)) {
        for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            cleanup(&mut entry.step);
        }
        self.forget();
    }

    fn keep(&mut self, step: S, what: Option<String>) {
        self.redo.clear();
        self.typing = false;
        self.push_undo(step, what);
    }

    fn push_undo(&mut self, step: S, what: Option<String>) {
        let bytes = self.weigh(&step);
        self.held += bytes;
        self.undo.push_back(Entry { step, what, bytes });
        self.trim();
    }

    /// Drop the oldest steps until the history is within what the window
    /// keeps, never dropping the newest for its weight alone.
    fn trim(&mut self) {
        while self.undo.len() > self.steps
            || (self.undo.len() > 1 && self.budget.is_some_and(|budget| self.held > budget.bytes))
        {
            let Some(oldest) = self.undo.pop_front() else {
                break;
            };
            self.held -= oldest.bytes;
        }
    }

    fn weigh(&self, step: &S) -> usize {
        self.budget.map_or(0, |budget| (budget.weigh)(step))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_with_cleanup_visits_both_lanes_before_dropping_owned_values() {
        use std::{cell::RefCell, rc::Rc};

        struct Step {
            id: usize,
            text: String,
            dropped: Rc<RefCell<Vec<usize>>>,
        }
        impl Drop for Step {
            fn drop(&mut self) {
                assert!(
                    self.text.is_empty(),
                    "cleanup must precede the owner's drop"
                );
                self.dropped.borrow_mut().push(self.id);
            }
        }

        let dropped = Rc::new(RefCell::new(Vec::new()));
        let step = |id| Step {
            id,
            text: format!("owned-{id}-é"),
            dropped: Rc::clone(&dropped),
        };
        let mut history = History::new(3).with_bytes(128, |s: &Step| s.text.len());
        history.record(step(1));
        history.record(step(2));
        let (second, turn) = history.take(Direction::Undo).unwrap();
        history.applied(turn, Applied::Done(second));
        assert_eq!((history.undo_steps(), history.redo_steps()), (1, 1));

        let mut cleaned = Vec::new();
        history.forget_with(|s| {
            cleaned.push(s.id);
            seeddesk_private_text::wipe_text(&mut s.text);
        });
        cleaned.sort_unstable();
        dropped.borrow_mut().sort_unstable();
        assert_eq!(cleaned, [1, 2]);
        assert_eq!(*dropped.borrow(), [1, 2]);
        assert_eq!(
            (history.undo_steps(), history.redo_steps(), history.bytes()),
            (0, 0, 0)
        );
        assert!(!history.typing);

        // Forgetting retains the configured budget and accepts fresh history.
        history.record_typing(step(3), |_, _| unreachable!());
        assert_eq!(history.bytes(), "owned-3-é".len());
        history.forget_with(|s| seeddesk_private_text::wipe_text(&mut s.text));
        assert_eq!(dropped.borrow().last(), Some(&3));
    }

    struct Editor {
        text: String,
        history: History<String>,
    }

    impl Editor {
        fn new(steps: usize) -> Self {
            Self {
                text: String::new(),
                history: History::new(steps),
            }
        }

        fn write(&mut self, text: &str) {
            self.history.record(self.text.clone());
            self.text = text.to_owned();
        }

        fn undo(&mut self) -> bool {
            let now = self.text.clone();
            self.history
                .undo_to(now)
                .map(|previous| self.text = previous)
                .is_some()
        }

        fn redo(&mut self) -> bool {
            let now = self.text.clone();
            self.history
                .redo_to(now)
                .map(|next| self.text = next)
                .is_some()
        }
    }

    #[test]
    fn retained_values_cover_both_stacks_and_eviction() {
        let mut history = History::new(2);
        history.record(1);
        history.record(2);
        history.record(3);
        assert_eq!(history.retained().copied().collect::<Vec<_>>(), [2, 3]);
        let (_, turn) = history.take(Direction::Undo).unwrap();
        history.applied(turn, Applied::Done(4));
        assert_eq!(history.retained().copied().collect::<Vec<_>>(), [2, 4]);
        history.forget();
        assert_eq!(history.retained().count(), 0);
    }

    #[test]
    fn nothing_can_be_undone_or_done_again_at_the_start() {
        let mut history = History::<String>::new(8);
        assert!(!history.can_undo());
        assert!(!history.can_redo());
        assert!(history.take(Direction::Undo).is_none());
        assert!(history.take(Direction::Redo).is_none());
        assert_eq!(history.undo_to(String::new()), None);
        assert_eq!(history.retract(), None);
    }

    #[test]
    fn a_step_is_taken_back_and_done_again() {
        let mut editor = Editor::new(8);
        editor.write("one");
        editor.write("two");
        assert!(editor.undo());
        assert_eq!(editor.text, "one");
        assert!(editor.undo());
        assert_eq!(editor.text, "");
        assert!(!editor.undo(), "there is nothing before the start");
        assert!(editor.redo());
        assert!(editor.redo());
        assert_eq!(editor.text, "two");
        assert!(!editor.redo());
        assert_eq!(editor.history.undo_steps(), 2);
        assert_eq!(editor.history.redo_steps(), 0);
    }

    #[test]
    fn a_new_step_ends_what_could_be_done_again() {
        let mut editor = Editor::new(8);
        editor.write("one");
        editor.write("two");
        assert!(editor.undo());
        assert!(editor.history.can_redo());
        editor.write("three");
        assert!(!editor.history.can_redo());
        assert!(editor.undo());
        assert_eq!(editor.text, "one");
    }

    #[test]
    fn the_history_stops_growing_and_keeps_the_newest_steps() {
        let mut editor = Editor::new(4);
        for index in 0..10 {
            editor.write(&index.to_string());
        }
        assert_eq!(editor.history.undo_steps(), 4);
        while editor.undo() {}
        assert_eq!(editor.text, "5", "the four newest steps are what is left");
    }

    #[test]
    fn the_steps_are_kept_within_what_they_may_weigh() {
        let mut history = History::new(100).with_bytes(10, String::len);
        for _ in 0..6 {
            history.record("abcd".to_owned());
        }
        assert_eq!(history.undo_steps(), 2, "two steps of four fit in ten");
        assert_eq!(history.bytes(), 8);
        history.record("x".repeat(64));
        assert_eq!(
            history.undo_steps(),
            1,
            "a step heavier than everything kept is still the one just done"
        );
        assert_eq!(history.bytes(), 64);
        assert_eq!(history.retract().map(|step| step.len()), Some(64));
        assert_eq!(history.bytes(), 0);
    }

    #[test]
    fn a_step_given_up_leaves_nothing_to_do_again() {
        let mut history = History::new(8);
        history.record(1);
        history.record(2);
        assert_eq!(history.newest(), Some(&2));
        assert_eq!(history.retract(), Some(2));
        assert!(!history.can_redo());
        assert_eq!(history.undo_to(9), Some(1));
    }

    #[test]
    fn forgetting_leaves_nothing_either_way() {
        let mut history = History::new(8).with_bytes(100, |step: &u32| *step as usize);
        history.record(5);
        history.record(6);
        assert_eq!(history.undo_to(7), Some(6));
        history.forget();
        assert!(!history.can_undo() && !history.can_redo());
        assert_eq!(history.bytes(), 0);
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Typed {
        at: usize,
        inserted: String,
    }

    fn type_into(history: &mut History<Typed>, text: &mut String, typed: &str) {
        let at = text.len();
        text.push_str(typed);
        history.record_typing(
            Typed {
                at,
                inserted: typed.to_owned(),
            },
            |run, next| {
                if run.at + run.inserted.len() == next.at {
                    run.inserted.push_str(&next.inserted);
                    Ok(())
                } else {
                    Err(next)
                }
            },
        );
    }

    fn undo_typing(history: &mut History<Typed>, text: &mut String) -> bool {
        let Some((step, turn)) = history.take(Direction::Undo) else {
            return false;
        };
        text.truncate(step.at);
        history.applied(turn, Applied::Done(step));
        true
    }

    #[test]
    fn a_run_of_typing_is_one_step() {
        let mut history = History::new(8);
        let mut text = String::new();
        for letter in ["w", "o", "r", "d"] {
            type_into(&mut history, &mut text, letter);
        }
        assert_eq!(history.undo_steps(), 1);
        assert!(undo_typing(&mut history, &mut text));
        assert_eq!(text, "", "one undo takes the whole word back");
    }

    #[test]
    fn ending_the_run_begins_the_next_step() {
        let mut history = History::new(8);
        let mut text = String::new();
        type_into(&mut history, &mut text, "one");
        type_into(&mut history, &mut text, " ");
        history.end_typing();
        type_into(&mut history, &mut text, "two");
        assert_eq!(history.undo_steps(), 2);
        assert!(undo_typing(&mut history, &mut text));
        assert_eq!(text, "one ");
    }

    #[test]
    fn a_keystroke_the_run_refuses_begins_a_run_of_its_own() {
        let mut history = History::new(8);
        let mut text = String::from("abc");
        type_into(&mut history, &mut text, "d");
        history.record_typing(
            Typed {
                at: 0,
                inserted: "z".to_owned(),
            },
            |run, next| {
                if run.at + run.inserted.len() == next.at {
                    Ok(())
                } else {
                    Err(next)
                }
            },
        );
        assert_eq!(history.undo_steps(), 2);
        assert_eq!(history.newest().map(|step| step.at), Some(0));
    }

    #[test]
    fn an_undo_ends_the_run_and_any_other_step_does_too() {
        let mut history = History::new(8);
        let mut text = String::new();
        type_into(&mut history, &mut text, "a");
        history.record(Typed {
            at: 1,
            inserted: String::new(),
        });
        type_into(&mut history, &mut text, "b");
        assert_eq!(history.undo_steps(), 3, "a recorded step ended the run");
        assert!(undo_typing(&mut history, &mut text));
        type_into(&mut history, &mut text, "c");
        assert_eq!(history.undo_steps(), 3, "and so did the undo");
    }

    #[test]
    fn a_run_joined_with_its_first_state_keeps_only_that() {
        // A window keeping the state before the first keystroke ignores the
        // rest of the run, and nothing can be done again after any of it.
        let mut history = History::new(8);
        history.record(0);
        assert_eq!(history.undo_to(1), Some(0));
        assert!(history.can_redo());
        history.record_typing(10, |_, _| Ok(()));
        assert!(!history.can_redo());
        history.record_typing(11, |_, _| Ok(()));
        assert_eq!(history.undo_steps(), 1);
        assert_eq!(history.newest(), Some(&10));
    }

    #[test]
    fn a_joined_step_is_weighed_again() {
        let mut history = History::new(8).with_bytes(6, |step: &String| step.len());
        history.record("abcd".to_owned());
        history.record_typing("x".to_owned(), |run, next| {
            run.push_str(&next);
            Ok(())
        });
        assert_eq!(history.bytes(), 5);
        history.record_typing("yz".to_owned(), |run, next| {
            run.push_str(&next);
            Ok(())
        });
        assert_eq!(
            history.undo_steps(),
            1,
            "the run outweighed the step before it"
        );
        assert_eq!(history.bytes(), 3);
    }

    #[test]
    fn a_refused_step_stays_to_be_tried_again() {
        let mut history = History::new(8);
        history.record_as(1, "the first");
        let (step, turn) = history.take(Direction::Undo).expect("a step");
        history.applied(turn, Applied::Refused(step));
        assert_eq!(history.undo_steps(), 1);
        assert!(!history.can_redo());
        let (step, turn) = history.take(Direction::Undo).expect("still there");
        assert_eq!((step, turn.what()), (1, Some("the first")));
    }

    #[test]
    fn a_step_that_means_nothing_any_more_is_passed_over() {
        let mut history = History::new(8);
        history.record(1);
        history.record(2);
        let (_, turn) = history.take(Direction::Undo).expect("the newest");
        history.applied(turn, Applied::Gone);
        let (step, turn) = history.take(Direction::Undo).expect("the one before");
        assert_eq!(step, 1);
        history.applied(turn, Applied::Done(3));
        assert_eq!(history.redo_steps(), 1, "only the step that was applied");
    }

    #[test]
    fn a_name_travels_with_its_step_both_ways() {
        let mut history = History::new(8);
        history.record_as("before", "the new entry");
        let (_, turn) = history.take(Direction::Undo).expect("a step");
        assert_eq!(turn.said(), "Undone: the new entry");
        history.applied(turn, Applied::Done("after"));
        let (step, turn) = history.take(Direction::Redo).expect("to do again");
        assert_eq!(step, "after");
        assert_eq!(turn.said(), "Done again: the new entry");
        history.applied(turn, Applied::Done("before"));
        let (_, turn) = history.take(Direction::Undo).expect("again");
        assert_eq!(turn.what(), Some("the new entry"));
    }

    #[test]
    fn every_window_says_the_same_words() {
        assert_eq!(Direction::Undo.said(None), "Undone");
        assert_eq!(Direction::Redo.said(None), "Done again");
        assert_eq!(Direction::Undo.nothing(), "There is nothing left to undo");
        assert_eq!(Direction::Redo.nothing(), "There is nothing to do again");
    }

    #[test]
    fn redoing_keeps_the_history_within_its_bounds() {
        let mut history = History::new(2).with_bytes(100, |step: &u32| *step as usize);
        history.record(10);
        history.record(20);
        assert_eq!(history.undo_to(30), Some(20));
        assert_eq!(history.redo_to(20), Some(30));
        assert_eq!(history.undo_steps(), 2);
        assert_eq!(history.bytes(), 30);
    }
}
