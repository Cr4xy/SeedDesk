//! Caps shm buffer rotation so slow page flips cannot OOM a 12 Hz painter; waits for compositor
//! release instead.
//! Each frame tracks damage since its own last paint (not the front buffer), matching damage
//! declared against the last attached frame.

use crate::geom::Rect;

/// Max held shm buffers per window: covers multiple displays at different refresh rates plus one
/// active draw.
pub const LIMIT: usize = 6;

/// Logical-pixel damage as a single bounding box rather than a rect list: over-painting is slower
/// but never wrong, avoiding rect merging/sorting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Damage {
    #[default]
    Nothing,
    Area(Rect),
    /// All of it. A frame nothing has ever been drawn into, a window that has
    /// been resized, and a frame drawn at a different number of buffer pixels
    /// to the logical one all mean this.
    Everything,
}

impl Damage {
    #[must_use]
    pub fn area(area: Rect) -> Self {
        if area.is_empty() {
            Self::Nothing
        } else {
            Self::Area(area)
        }
    }

    #[must_use]
    pub fn with(self, other: Self) -> Self {
        match (self, other) {
            (Self::Everything, _) | (_, Self::Everything) => Self::Everything,
            (Self::Nothing, only) | (only, Self::Nothing) => only,
            (Self::Area(one), Self::Area(two)) => Self::Area(one.union(two)),
        }
    }

    #[must_use]
    pub fn box_in(self, window: Rect) -> Option<Rect> {
        let area = match self {
            Self::Nothing => return None,
            Self::Everything => window,
            Self::Area(area) => area.intersect(window),
        };
        (!area.is_empty()).then_some(area)
    }

    #[must_use]
    pub const fn is_everything(self) -> bool {
        matches!(self, Self::Everything)
    }
}

struct Frame<S> {
    slot: S,
    bytes: usize,
    /// The window these pixels are of, in the buffer's own pixels. Two window
    /// sizes can want the same number of bytes, and a frame made for the other
    /// one is not a stale copy of this one.
    shape: (i32, i32),
    stale: Damage,
    newest: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Painting {
    index: usize,
    repaint: Damage,
}

impl Painting {
    #[must_use]
    pub const fn index(self) -> usize {
        self.index
    }

    /// How much of it must be painted. A window that paints whole frames
    /// ignores this; one that paints only what changed paints exactly this
    /// much and declares exactly this much to the compositor.
    #[must_use]
    pub const fn repaint(self) -> Damage {
        self.repaint
    }
}

pub struct Frames<S> {
    frames: Vec<Frame<S>>,
    /// Queries compositor retention directly rather than refcounting or tying to a toolkit type, so
    /// stalled-compositor behavior is testable.
    held: fn(&S) -> bool,
    /// Damage since last present (take_presented); used by GPU-drawn windows that retain their own
    /// pixels and repaint only on change.
    presented: Damage,
}

impl<S> Frames<S> {
    #[must_use]
    pub const fn new(held: fn(&S) -> bool) -> Self {
        Self {
            frames: Vec::new(),
            held,
            presented: Damage::Everything,
        }
    }

    /// Marks both per-frame stale state and presented damage; whole-frame painters call changed()
    /// alone so presented is not dirtied.
    pub fn window_changed(&mut self, damage: Damage) {
        self.presented = self.presented.with(damage);
        self.changed(damage);
    }

    pub fn take_presented(&mut self) -> Damage {
        std::mem::take(&mut self.presented)
    }

    pub fn changed(&mut self, damage: Damage) {
        if damage == Damage::Nothing {
            return;
        }
        for frame in &mut self.frames {
            frame.stale = frame.stale.with(damage);
        }
    }

    /// Returns None if all slots are compositor-held; caller keeps accumulating damage and retries
    /// on release.
    /// Mismatched-shape frames are dropped only after compositor release and count toward LIMIT
    /// until then.
    pub fn next(
        &mut self,
        width: i32,
        height: i32,
        make: impl FnOnce(usize) -> Option<S>,
    ) -> Option<Painting> {
        let bytes = usize::try_from(width)
            .ok()?
            .checked_mul(4)?
            .checked_mul(usize::try_from(height).ok()?)?;
        if bytes == 0 {
            return None;
        }
        let held = self.held;
        self.frames
            .retain(|frame| frame.bytes == bytes || held(&frame.slot));
        if let Some(index) = self
            .frames
            .iter()
            .position(|frame| frame.bytes == bytes && !held(&frame.slot))
        {
            let frame = &mut self.frames[index];
            if frame.shape != (width, height) {
                frame.shape = (width, height);
                frame.stale = Damage::Everything;
                frame.newest = false;
            }
            return Some(Painting {
                index,
                repaint: frame.stale,
            });
        }
        if self.frames.len() >= LIMIT {
            return None;
        }
        let slot = make(bytes)?;
        self.frames.push(Frame {
            slot,
            bytes,
            shape: (width, height),
            stale: Damage::Everything,
            newest: false,
        });
        Some(Painting {
            index: self.frames.len() - 1,
            repaint: Damage::Everything,
        })
    }

    /// Buffers currently held by the compositor; a decrease permits a retry.
    pub fn compositor_held_count(&self) -> usize {
        self.frames
            .iter()
            .filter(|frame| (self.held)(&frame.slot))
            .count()
    }

    /// Must be called only after drawing finishes so failed buffer allocation or aborted paints
    /// leave the frame's stale damage intact.
    pub fn painted(&mut self, painting: Painting) {
        if painting.index < self.frames.len() {
            for frame in &mut self.frames {
                frame.newest = false;
            }
            let frame = &mut self.frames[painting.index];
            frame.stale = Damage::Nothing;
            frame.newest = true;
        }
    }

    #[must_use]
    pub fn newest(&self) -> Option<usize> {
        self.frames.iter().position(|frame| frame.newest)
    }

    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&S> {
        self.frames.get(index).map(|frame| &frame.slot)
    }

    #[must_use]
    pub fn stale(&self, index: usize) -> Damage {
        self.frames
            .get(index)
            .map_or(Damage::Everything, |frame| frame.stale)
    }

    /// The memory one answered frame names, to paint into when it is memory
    /// of this process's own rather than shared with a compositor.
    pub fn slot_mut(&mut self, index: usize) -> Option<&mut S> {
        self.frames.get_mut(index).map(|frame| &mut frame.slot)
    }

    #[must_use]
    pub fn held_count(&self) -> usize {
        self.frames.len()
    }
}

#[cfg(test)]
mod tests {
    use super::{Damage, Frames, Painting, LIMIT};
    use crate::geom::Rect;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Fake {
        held: Rc<Cell<bool>>,
        bytes: usize,
    }

    fn held(frame: &Fake) -> bool {
        frame.held.get()
    }

    struct Window {
        frames: Frames<Fake>,
        made: Vec<Fake>,
    }

    const WIDE: (i32, i32) = (3840, 2032);
    const SMALL: (i32, i32) = (800, 600);
    const FRAME: usize = 3840 * 2032 * 4;

    impl Window {
        fn new() -> Self {
            Self {
                frames: Frames::new(held),
                made: Vec::new(),
            }
        }

        fn painted(&mut self, (width, height): (i32, i32)) -> Option<(Damage, Fake)> {
            let made = &mut self.made;
            let painting = self.frames.next(width, height, |bytes| {
                let frame = Fake {
                    held: Rc::new(Cell::new(false)),
                    bytes,
                };
                made.push(frame.clone());
                Some(frame)
            })?;
            let frame = self
                .frames
                .slot(painting.index())
                .expect("the answered frame")
                .clone();
            assert_eq!(
                frame.bytes,
                usize::try_from(width * height * 4).expect("a sane window"),
                "a frame is drawn at its own size"
            );
            assert!(
                !held(&frame),
                "a frame the compositor has is not drawn over"
            );
            self.frames.painted(painting);
            Some((painting.repaint(), frame))
        }

        fn draw(&mut self, shape: (i32, i32)) -> Option<Damage> {
            let (drawn, frame) = self.painted(shape)?;
            frame.held.set(true);
            Some(drawn)
        }

        /// Simulates real Wayland buffer handoff: attaching a new frame releases the previous one,
        /// so the next free slot is two commits old.
        fn commit(&mut self, shape: (i32, i32)) -> Option<Damage> {
            let (drawn, frame) = self.painted(shape)?;
            for made in &self.made {
                made.held.set(false);
            }
            frame.held.set(true);
            Some(drawn)
        }

        fn compositor_caught_up(&self) {
            for frame in &self.made {
                frame.held.set(false);
            }
        }

        fn bytes_made(&self) -> usize {
            self.made.iter().map(|frame| frame.bytes).sum()
        }
    }

    #[test]
    fn a_compositor_that_answers_nothing_cannot_make_this_window_grow() {
        // Regression scenario: 12 Hz spinner for 2 minutes against a stalled compositor must not
        // allocate unbounded 4K shm buffers.
        let mut window = Window::new();
        let mut drawn = 0;
        for _ in 0..2 * 60 * 12 {
            if window.draw(WIDE).is_some() {
                drawn += 1;
            }
        }
        assert_eq!(drawn, LIMIT, "only what may be held at once was drawn");
        assert_eq!(
            window.bytes_made(),
            LIMIT * FRAME,
            "and no more shared memory than that was ever asked for"
        );
        assert!(
            window.bytes_made() < 512 * 1024 * 1024,
            "which stays a bounded amount of this machine's memory"
        );

        window.compositor_caught_up();
        assert!(window.draw(WIDE).is_some());
        assert_eq!(window.bytes_made(), LIMIT * FRAME);
    }

    #[test]
    fn a_compositor_release_changes_the_retry_count_without_dropping_storage() {
        let mut window = Window::new();
        assert!(window.draw(SMALL).is_some());
        assert!(window.draw(SMALL).is_some());
        assert_eq!(window.frames.held_count(), 2);
        assert_eq!(window.frames.compositor_held_count(), 2);
        window.made[0].held.set(false);
        assert_eq!(window.frames.compositor_held_count(), 1);
        assert_eq!(window.frames.held_count(), 2);
        window.compositor_caught_up();
        assert_eq!(window.frames.compositor_held_count(), 0);
        assert_eq!(window.frames.held_count(), 2);
    }

    #[test]
    fn a_frame_the_compositor_let_go_of_is_drawn_into_again() {
        let mut window = Window::new();
        assert!(window.draw(WIDE).is_some());
        assert_eq!(window.made.len(), 1);
        window.compositor_caught_up();
        for _ in 0..100 {
            assert!(window.draw(WIDE).is_some());
            window.compositor_caught_up();
        }
        assert_eq!(
            window.made.len(),
            1,
            "a window nothing is waiting for draws into one frame"
        );
    }

    #[test]
    fn frames_of_a_size_this_window_no_longer_draws_are_let_go_of() {
        let mut window = Window::new();
        assert!(window.draw(SMALL).is_some());
        window.compositor_caught_up();
        assert!(window.draw(WIDE).is_some());
        assert_eq!(
            window.frames.held_count(),
            1,
            "the size it stopped drawing at was let go of rather than kept"
        );

        // Guard against bypassing LIMIT via rapid resizes while the compositor is still holding
        // older-size buffers.
        let mut window = Window::new();
        for height in 1..=LIMIT + 4 {
            window.draw((256, i32::try_from(height).expect("a small number")));
        }
        assert_eq!(window.frames.held_count(), LIMIT);
        assert_eq!(window.made.len(), LIMIT);
    }

    #[test]
    fn a_frame_with_no_pixels_in_it_is_never_asked_for() {
        let mut window = Window::new();
        assert!(window.draw((0, 600)).is_none());
        assert!(window.draw((800, 0)).is_none());
        assert!(window.draw((-4, 600)).is_none());
        assert!(window.made.is_empty());
    }

    #[test]
    fn shared_memory_this_window_cannot_get_is_a_frame_not_drawn() {
        let mut frames: Frames<Fake> = Frames::new(held);
        assert_eq!(frames.next(WIDE.0, WIDE.1, |_| None), None);
        assert_eq!(
            frames.held_count(),
            0,
            "and leaves nothing behind to be counted as held"
        );
    }

    #[test]
    fn the_newest_frame_is_the_one_painted_last_until_its_size_changes() {
        let mut window = Window::new();
        assert_eq!(window.frames.newest(), None, "nothing painted yet");
        window.draw(WIDE);
        assert_eq!(window.frames.newest(), Some(0));
        window.draw(WIDE);
        assert_eq!(window.frames.newest(), Some(1));
        window.frames.changed(Damage::Everything);
        assert_eq!(
            window.frames.newest(),
            Some(1),
            "a change not yet painted leaves what is shown as it was"
        );
        window.made[0].held.set(false);
        window.made[1].held.set(false);
        window.frames.next(SMALL.0, SMALL.1, |_| None);
        assert_eq!(
            window.frames.newest(),
            None,
            "a frame of another size is not what the window shows"
        );
    }

    #[test]
    fn a_frame_says_what_has_changed_since_its_own_pixels_were_made() {
        let face = Rect::new(40, 30, 120, 120);
        let row = Rect::new(0, 300, 400, 20);
        let note = Rect::new(0, 380, 400, 20);
        let mut window = Window::new();

        // First two commits both paint Everything to prime the 2-buffer rotation (one held by
        // compositor, one drawn by window).
        assert_eq!(window.commit(WIDE), Some(Damage::Everything));
        window.frames.changed(Damage::area(face));
        assert_eq!(window.commit(WIDE), Some(Damage::Everything));
        assert_eq!(window.made.len(), 2);

        // Now the frame that comes round is the one from two commits back,
        // and catching it up means both changes since — not just the one that
        // asked for this frame.
        window.frames.changed(Damage::area(row));
        assert_eq!(
            window.commit(WIDE),
            Some(Damage::Area(face.union(row))),
            "a frame from further back catches up on everything since"
        );
        window.frames.changed(Damage::area(note));
        assert_eq!(
            window.commit(WIDE),
            Some(Damage::Area(row.union(note))),
            "and the next one on the two changes since it was drawn"
        );
        assert_eq!(
            window.made.len(),
            2,
            "a window nothing is waiting for rotates between two frames"
        );
    }

    #[test]
    fn a_steady_change_settles_on_the_one_box_that_keeps_changing() {
        let face = Rect::new(40, 30, 120, 120);
        let mut window = Window::new();
        for _ in 0..2 {
            window.frames.changed(Damage::area(face));
            window.commit(WIDE);
        }
        for _ in 0..8 {
            window.frames.changed(Damage::area(face));
            assert_eq!(
                window.commit(WIDE),
                Some(Damage::Area(face)),
                "a clock ticking in one place redraws that place and no more"
            );
        }
    }

    #[test]
    fn a_window_that_changed_size_draws_the_whole_of_the_new_one() {
        let mut window = Window::new();
        window.draw(WIDE);
        window.compositor_caught_up();
        window.frames.changed(Damage::area(Rect::new(0, 0, 4, 4)));
        window.draw(WIDE);
        window.compositor_caught_up();

        // The same bytes, a different window: 2032 by 3840 is 3840 by 2032
        // turned on its side, and its pixels are somewhere else entirely.
        assert_eq!(
            window.draw((WIDE.1, WIDE.0)),
            Some(Damage::Everything),
            "a frame made for another window is not a stale copy of this one"
        );
    }

    #[test]
    fn a_frame_that_was_not_drawn_stays_as_stale_as_it_is() {
        let mut frames: Frames<Fake> = Frames::new(held);
        let painting = frames
            .next(WIDE.0, WIDE.1, |bytes| {
                Some(Fake {
                    held: Rc::new(Cell::new(false)),
                    bytes,
                })
            })
            .expect("a frame");
        assert_eq!(painting.repaint(), Damage::Everything);
        let again = frames
            .next(WIDE.0, WIDE.1, |_| None)
            .expect("the same frame");
        assert_eq!(again.index(), painting.index());
        assert_eq!(again.repaint(), Damage::Everything);
    }

    #[test]
    fn changes_add_up_and_an_empty_one_is_no_change_at_all() {
        let one = Rect::new(10, 10, 10, 10);
        let two = Rect::new(100, 100, 10, 10);
        assert_eq!(Damage::area(Rect::EMPTY), Damage::Nothing);
        assert_eq!(Damage::Nothing.with(Damage::area(one)), Damage::Area(one));
        assert_eq!(Damage::area(one).with(Damage::Nothing), Damage::Area(one));
        assert_eq!(
            Damage::area(one).with(Damage::area(two)),
            Damage::Area(one.union(two))
        );
        assert_eq!(
            Damage::area(one).with(Damage::Everything),
            Damage::Everything
        );
        assert_eq!(
            Damage::Everything.with(Damage::area(one)),
            Damage::Everything
        );
    }

    #[test]
    fn a_box_to_paint_is_always_inside_the_window_it_is_of() {
        let window = Rect::new(0, 0, 400, 300);
        assert_eq!(Damage::Nothing.box_in(window), None);
        assert_eq!(Damage::Everything.box_in(window), Some(window));
        assert_eq!(
            Damage::Area(Rect::new(380, 290, 100, 100)).box_in(window),
            Some(Rect::new(380, 290, 20, 10)),
            "a change reaching past the edge is painted as far as the edge"
        );
        assert_eq!(
            Damage::Area(Rect::new(500, 0, 10, 10)).box_in(window),
            None,
            "and one entirely outside it is no painting at all"
        );
        assert_eq!(Damage::Everything.box_in(Rect::EMPTY), None);
    }

    #[test]
    fn only_the_whole_window_says_a_painter_may_work_unclipped() {
        assert!(Damage::Everything.is_everything());
        assert!(!Damage::Nothing.is_everything());
        assert!(!Damage::Area(Rect::new(0, 0, 4, 4)).is_everything());
    }

    #[test]
    fn an_answered_painting_names_its_frame_and_its_work() {
        let mut frames: Frames<Fake> = Frames::new(held);
        let painting: Painting = frames
            .next(8, 8, |bytes| {
                Some(Fake {
                    held: Rc::new(Cell::new(false)),
                    bytes,
                })
            })
            .expect("a frame");
        assert_eq!(painting.index(), 0);
        assert_eq!(painting.repaint(), Damage::Everything);
    }
}

#[cfg(test)]
mod refused_replacement {
    use super::*;
    #[test]
    fn a_failed_replacement_retires_free_old_storage_before_allocating() {
        let mut frames = Frames::new(|_: &Vec<u8>| false);
        let first = frames.next(2, 2, |bytes| Some(vec![7; bytes])).unwrap();
        frames.painted(first);
        frames.changed(Damage::Everything);
        assert!(frames.next(3, 3, |_| None).is_none());
        assert!(frames.slot(first.index()).is_none());
        let again = frames.next(3, 3, |bytes| Some(vec![8; bytes])).unwrap();
        assert_eq!(again.repaint(), Damage::Everything);
    }
}
