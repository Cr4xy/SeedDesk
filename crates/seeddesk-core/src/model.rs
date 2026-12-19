use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    #[must_use]
    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    #[must_use]
    pub fn contains(self, point: Point) -> bool {
        point.x >= f64::from(self.x)
            && point.y >= f64::from(self.y)
            && point.x < f64::from(self.right())
            && point.y < f64::from(self.bottom())
    }
}

/// Models a Wayland `wl_region` as separate `included`/`excluded` rects rather than flattening into
/// a cover, which would either admit excluded areas or shrink the allowed region.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PointerRegion {
    included: Vec<Rect>,
    excluded: Vec<Rect>,
}

impl PointerRegion {
    /// The whole of one rectangle, which is what a client that named no region
    /// of its own is asking for.
    #[must_use]
    pub fn inside(rectangle: Rect) -> Self {
        Self {
            included: vec![rectangle],
            excluded: Vec::new(),
        }
    }

    #[must_use]
    pub const fn new(included: Vec<Rect>, excluded: Vec<Rect>) -> Self {
        Self { included, excluded }
    }

    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        self.included
            .iter()
            .copied()
            .any(|rectangle| rectangle.contains(point))
            && !self
                .excluded
                .iter()
                .copied()
                .any(|rectangle| rectangle.contains(point))
    }

    #[must_use]
    pub fn constrain(&self, candidate: Point, previous: Point) -> Option<Point> {
        let confined = clamp_into(candidate, previous, &self.included);
        self.contains(confined).then_some(confined)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self
            .included
            .iter()
            .any(|rectangle| rectangle.width > 0 && rectangle.height > 0)
    }
}

/// Granted Wayland pointer-constraint state shared between the input thread and cursor-render
/// thread; policy decisions about granting a request happen elsewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PointerLimit {
    /// The pointer does not move at all. The hand's motion still reaches the
    /// client, as motion rather than as a position.
    Locked,
    Confined(PointerRegion),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Starting,
    Active,
    Inactive,
    Stopping,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    ResumeDevices,
    SuspendDevices,
    RedrawAll,
    Stop,
}

/// Records both `previous` and `current` pointer positions because every output overlapping either
/// endpoint must redraw to clear the old cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerMove {
    pub previous: Point,
    pub current: Point,
}

/// Shared between input and render threads; never hold this lock across a syscall or rendering will
/// stall pointer input.
#[derive(Debug, Default)]
pub struct SharedPointer {
    state: Mutex<PointerState>,
}

#[derive(Debug, Default)]
struct PointerState {
    outputs: Vec<Rect>,
    /// Maps libinput `WL_OUTPUT` names to layout rects so associated touchscreens map within their
    /// own display while unassociated absolute pointers keep whole-desktop mapping.
    named_outputs: BTreeMap<String, Rect>,
    display_input_mappings: BTreeMap<String, crate::desktop_protocol::DisplayInputMapping>,
    pointer: Point,
    /// Active pointer constraint, stored beside `pointer` rather than on the loop thread so the
    /// input thread enforces it immediately instead of letting the pointer escape for a frame.
    limit: Option<PointerLimit>,
}

impl SharedPointer {
    #[must_use]
    pub fn new(outputs: Vec<Rect>) -> Self {
        let pointer = outputs.first().map_or(Point::default(), |output| Point {
            x: f64::from(output.x + output.width / 2),
            y: f64::from(output.y + output.height / 2),
        });
        Self {
            state: Mutex::new(PointerState {
                outputs,
                named_outputs: BTreeMap::new(),
                display_input_mappings: BTreeMap::new(),
                pointer,
                limit: None,
            }),
        }
    }

    /// Recovers poisoned lock state rather than propagating panics, because an unreadable pointer
    /// leaves the entire desktop without a cursor or clicks.
    fn state(&self) -> std::sync::MutexGuard<'_, PointerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn position(&self) -> Point {
        self.state().pointer
    }

    #[must_use]
    pub fn outputs(&self) -> Vec<Rect> {
        self.state().outputs.clone()
    }

    /// The one rectangle every output fits inside, which is the space an
    /// absolute pointing device reports its position within.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let state = self.state();
        let first = *state.outputs.first()?;
        Some(
            state
                .outputs
                .iter()
                .copied()
                .skip(1)
                .fold(first, Rect::union),
        )
    }

    #[must_use]
    pub fn named_output(&self, name: &str) -> Option<Rect> {
        self.state().named_outputs.get(name).copied()
    }

    /// Restate libinput output associations after the compositor has rebuilt
    /// its validated layout. Unknown rectangles are discarded rather than
    /// creating a second source of output geometry truth.
    pub fn name_outputs(&self, outputs: impl IntoIterator<Item = (String, Rect)>) {
        let mut state = self.state();
        let rectangles = state.outputs.clone();
        state.named_outputs = outputs
            .into_iter()
            .filter(|(_, rectangle)| rectangles.contains(rectangle))
            .collect();
    }

    pub fn map_display_inputs(
        &self,
        mappings: impl IntoIterator<Item = (String, crate::desktop_protocol::DisplayInputMapping)>,
    ) {
        let mut state = self.state();
        state.display_input_mappings = mappings
            .into_iter()
            .filter(|(_, mapping)| state.outputs.contains(&mapping.rectangle))
            .collect();
    }

    /// Named direct devices use the connector's inverse presentation map;
    /// unnamed absolute devices address the complete logical desktop.
    #[must_use]
    pub fn direct_position(&self, name: Option<&str>, normalized: Point) -> Option<Point> {
        if let Some(name) = name {
            return self
                .state()
                .display_input_mappings
                .get(name)?
                .position(normalized);
        }
        let bounds = self.bounds()?;
        Some(Point {
            x: f64::from(bounds.x) + normalized.x * f64::from(bounds.width),
            y: f64::from(bounds.y) + normalized.y * f64::from(bounds.height),
        })
    }

    #[must_use]
    pub fn direct_pointer_position(&self, name: Option<&str>, normalized: Point) -> Option<Point> {
        if let Some(name) = name {
            return self
                .state()
                .display_input_mappings
                .get(name)?
                .pointer_position(normalized);
        }
        self.direct_position(None, normalized)
    }

    pub fn move_by(&self, dx: f64, dy: f64) -> Option<PointerMove> {
        let mut state = self.state();
        if state.outputs.is_empty() || !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let candidate = Point {
            x: state.pointer.x + dx,
            y: state.pointer.y + dy,
        };
        state.apply(candidate)
    }

    pub fn set_absolute(&self, x: f64, y: f64) -> Option<PointerMove> {
        let mut state = self.state();
        if state.outputs.is_empty() || !x.is_finite() || !y.is_finite() {
            return None;
        }
        state.apply(Point { x, y })
    }

    /// Sets or clears a Wayland pointer constraint: `Confined` draws an outside pointer into the
    /// region (e.g. when shrinking), whereas `Locked` leaves it exactly where it was.
    pub fn limit(&self, limit: Option<PointerLimit>) -> Option<PointerMove> {
        let mut state = self.state();
        if state.limit == limit {
            return None;
        }
        state.limit = limit;
        let resting = state.pointer;
        state.apply(resting)
    }

    /// Atomically warps to `(x, y)` and locks so concurrent mouse motion cannot shift the cursor
    /// between placing and locking when returning a pointer hold to a client.
    pub fn place_and_lock(&self, x: f64, y: f64) -> Option<PointerMove> {
        let mut state = self.state();
        if state.outputs.is_empty() || !x.is_finite() || !y.is_finite() {
            return None;
        }
        state.limit = None;
        let moved = state.apply(Point { x, y });
        state.limit = Some(PointerLimit::Locked);
        moved
    }

    /// Updates display rects and clamps the pointer onto existing outputs (display bounds override
    /// client limits on unplugged monitors); returns a move only if this clamp shifted it,
    /// distinguishing broker placement from queued physical motion.
    pub fn reconfigure_outputs(&self, outputs: Vec<Rect>) -> Option<PointerMove> {
        let mut state = self.state();
        let previous = state.pointer;
        state.pointer = if outputs.is_empty() {
            Point::default()
        } else {
            clamp_into(state.pointer, state.pointer, &outputs)
        };
        state.outputs = outputs;
        state.named_outputs.clear();
        state.display_input_mappings.clear();
        (state.pointer != previous).then_some(PointerMove {
            previous,
            current: state.pointer,
        })
    }
}

impl PointerState {
    fn apply(&mut self, candidate: Point) -> Option<PointerMove> {
        let previous = self.pointer;
        let candidate = self.admit(candidate)?;
        let current = clamp_into(candidate, previous, &self.outputs);
        if current == previous {
            return None;
        }
        self.pointer = current;
        Some(PointerMove { previous, current })
    }

    /// Resolves `candidate` against the active constraint: confinement slides diagonally along
    /// outer edges to the nearest valid point, while points inside an excluded cutout stop
    /// outright.
    fn admit(&self, candidate: Point) -> Option<Point> {
        match &self.limit {
            None => Some(candidate),
            Some(PointerLimit::Locked) => None,
            Some(PointerLimit::Confined(region)) => region.constrain(candidate, self.pointer),
        }
    }
}

#[derive(Debug)]
pub struct CompositorModel {
    session: SessionState,
    pointer: Arc<SharedPointer>,
    submitted: Vec<bool>,
    completed: Vec<bool>,
    /// Page flips completed per output since the last sample, which is what a
    /// frame rate is measured from. Readiness needs only the first flip of
    /// each output; this keeps counting past it.
    presented: Vec<u32>,
}

impl CompositorModel {
    #[must_use]
    pub fn new(outputs: Vec<Rect>) -> Self {
        Self::sharing(Arc::new(SharedPointer::new(outputs)))
    }

    #[must_use]
    pub fn sharing(pointer: Arc<SharedPointer>) -> Self {
        let count = pointer.outputs().len();
        Self {
            session: SessionState::Starting,
            pointer,
            submitted: vec![false; count],
            completed: vec![false; count],
            presented: vec![0; count],
        }
    }

    #[must_use]
    pub const fn session(&self) -> SessionState {
        self.session
    }

    #[must_use]
    pub fn pointer(&self) -> Point {
        self.pointer.position()
    }

    #[must_use]
    pub fn outputs(&self) -> Vec<Rect> {
        self.pointer.outputs()
    }

    pub fn activate(&mut self) -> Vec<Action> {
        self.session = SessionState::Active;
        vec![Action::ResumeDevices, Action::RedrawAll]
    }

    pub fn reconfigure_outputs(&mut self, outputs: Vec<Rect>) -> Option<PointerMove> {
        let count = outputs.len();
        let moved = self.pointer.reconfigure_outputs(outputs);
        self.submitted = vec![false; count];
        self.completed = vec![false; count];
        // A rate is only ever reported against the outputs it was measured
        // on, so a topology that changed under a sample starts the count over
        // rather than crediting a new output with an old output's frames.
        self.presented = vec![0; count];
        moved
    }

    pub fn deactivate(&mut self) -> Vec<Action> {
        self.session = SessionState::Inactive;
        vec![Action::SuspendDevices]
    }

    pub fn stop(&mut self) -> Vec<Action> {
        self.session = SessionState::Stopping;
        vec![Action::Stop]
    }

    pub fn move_pointer(&mut self, dx: f64, dy: f64) -> bool {
        self.pointer.move_by(dx, dy).is_some()
    }

    pub fn set_pointer_absolute(&mut self, x: f64, y: f64) -> Option<PointerMove> {
        self.pointer.set_absolute(x, y)
    }

    pub fn limit_pointer(&mut self, limit: Option<PointerLimit>) -> Option<PointerMove> {
        self.pointer.limit(limit)
    }

    pub fn place_and_lock_pointer(&mut self, x: f64, y: f64) -> Option<PointerMove> {
        self.pointer.place_and_lock(x, y)
    }

    pub fn frame_submitted(&mut self, output: usize) {
        if let Some(value) = self.submitted.get_mut(output) {
            *value = true;
        }
    }

    pub fn page_flip_completed(&mut self, output: usize) {
        if let Some(value) = self.presented.get_mut(output) {
            *value = value.saturating_add(1);
        }
        if self.submitted.get(output) == Some(&true) {
            if let Some(value) = self.completed.get_mut(output) {
                *value = true;
            }
        }
    }

    pub fn take_presented_frames(&mut self) -> Vec<u32> {
        let count = self.presented.len();
        std::mem::replace(&mut self.presented, vec![0; count])
    }

    #[must_use]
    pub fn ready(&self) -> bool {
        self.session == SessionState::Active
            && !self.completed.is_empty()
            && self.completed.iter().all(|completed| *completed)
    }

    #[must_use]
    pub fn may_submit_frame(&self) -> bool {
        self.session == SessionState::Active
    }
}

/// Clamps `candidate` to the nearest point in `rectangles` (sliding along edges instead of stopping
/// dead), returning `previous` if `rectangles` is empty.
fn clamp_into(candidate: Point, previous: Point, rectangles: &[Rect]) -> Point {
    if rectangles
        .iter()
        .copied()
        .any(|rectangle| rectangle.contains(candidate))
    {
        return candidate;
    }

    rectangles
        .iter()
        .copied()
        .filter(|rectangle| rectangle.width > 0 && rectangle.height > 0)
        .map(|output| {
            let max_x = f64::from(output.right() - 1);
            let max_y = f64::from(output.bottom() - 1);
            let point = Point {
                x: candidate.x.clamp(f64::from(output.x), max_x),
                y: candidate.y.clamp(f64::from(output.y), max_y),
            };
            let distance = (candidate.x - point.x).powi(2) + (candidate.y - point.y).powi(2);
            (distance, point)
        })
        .min_by(|left, right| left.0.total_cmp(&right.0))
        .map_or(previous, |(_, point)| point)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn pt(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn output() -> Rect {
        rect(0, 0, 1920, 1080)
    }

    fn second_output() -> Rect {
        rect(1920, 0, 1920, 1080)
    }

    #[test]
    fn a_move_reports_where_the_pointer_came_from() {
        let pointer = SharedPointer::new(vec![output()]);
        let from = pointer.position();

        let moved = pointer
            .move_by(10.0, -20.0)
            .expect("a motion inside the output moves the pointer");

        assert_eq!(moved.previous, from);
        assert_eq!(moved.current, pointer.position());
        assert_eq!(moved.current.x, from.x + 10.0);
        assert_eq!(moved.current.y, from.y - 20.0);
        assert!(
            pointer.move_by(0.0, 0.0).is_none(),
            "a motion that changes nothing must not report one"
        );
    }

    #[test]
    fn the_thread_following_the_mouse_writes_the_pointer_the_model_reads() {
        let pointer = Arc::new(SharedPointer::new(vec![output()]));
        let model = CompositorModel::sharing(Arc::clone(&pointer));
        let start = model.pointer();

        let following = Arc::clone(&pointer);
        std::thread::spawn(move || {
            for _ in 0..500 {
                following.move_by(1.0, 0.0);
            }
        })
        .join()
        .expect("the thread following the mouse finished");

        assert_eq!(model.pointer().x, start.x + 500.0);
        assert_eq!(model.pointer(), pointer.position());
    }

    #[test]
    fn absolute_bounds_span_every_output() {
        let pointer = SharedPointer::new(vec![output(), rect(1920, 200, 1280, 1024)]);

        assert_eq!(pointer.bounds(), Some(rect(0, 0, 3200, 1224)));
        assert_eq!(
            SharedPointer::new(Vec::new()).bounds(),
            None,
            "a session driving no display gives an absolute device nothing to report against"
        );
    }

    #[test]
    fn direct_input_output_names_follow_only_the_current_layout() {
        let first = output();
        let second = rect(1920, 0, 1280, 1024);
        let pointer = SharedPointer::new(vec![first, second]);
        pointer.name_outputs([
            ("card0-Virtual-1".to_owned(), first),
            ("card1-Virtual-1".to_owned(), second),
            ("not-connected".to_owned(), rect(9_000, 0, 10, 10)),
        ]);

        assert_eq!(pointer.named_output("card0-Virtual-1"), Some(first));
        assert_eq!(pointer.named_output("card1-Virtual-1"), Some(second));
        assert_eq!(pointer.named_output("not-connected"), None);

        let _ = pointer.reconfigure_outputs(vec![first]);
        assert_eq!(
            pointer.named_output("card0-Virtual-1"),
            None,
            "a topology change must not retain a stale direct-device mapping"
        );
    }

    #[test]
    fn readiness_requires_every_completed_flip() {
        let mut model = CompositorModel::new(vec![output(), second_output()]);
        model.activate();
        model.frame_submitted(0);
        model.page_flip_completed(0);
        assert!(!model.ready());
        model.frame_submitted(1);
        model.page_flip_completed(1);
        assert!(model.ready());
    }

    #[test]
    fn presented_frames_are_counted_per_output_and_drained_by_the_sample() {
        let mut model = CompositorModel::new(vec![output(), second_output()]);
        model.activate();
        for _ in 0..3 {
            model.frame_submitted(0);
            model.page_flip_completed(0);
        }
        model.frame_submitted(1);
        model.page_flip_completed(1);

        assert_eq!(model.take_presented_frames(), vec![3, 1]);
        assert_eq!(
            model.take_presented_frames(),
            vec![0, 0],
            "a sample must not report frames an earlier sample already reported"
        );

        model.frame_submitted(1);
        model.page_flip_completed(1);
        let _ = model.reconfigure_outputs(vec![output()]);
        assert_eq!(
            model.take_presented_frames(),
            vec![0],
            "a changed output topology must not carry an old output's frames into the new one"
        );
    }

    #[test]
    fn inactive_session_never_submits() {
        let mut model = CompositorModel::new(vec![output()]);
        model.activate();
        assert!(model.may_submit_frame());
        model.deactivate();
        assert!(!model.may_submit_frame());
    }

    #[test]
    fn output_reconfiguration_preserves_pointer_and_session() {
        let mut model = CompositorModel::new(vec![output()]);
        model.activate();
        model.move_pointer(125.0, 75.0);
        let pointer = model.pointer();

        assert_eq!(model.reconfigure_outputs(vec![output()]), None);

        assert_eq!(model.pointer(), pointer);
        assert_eq!(model.session(), SessionState::Active);
        assert!(!model.ready());
    }

    #[test]
    fn output_reconfiguration_clamps_pointer_from_a_removed_output() {
        let mut model = CompositorModel::new(vec![output(), second_output()]);
        let _ = model.set_pointer_absolute(2500.0, 500.0);

        let moved = model.reconfigure_outputs(vec![output()]).unwrap();
        assert_eq!(moved.previous, pt(2500.0, 500.0));
        assert_eq!(moved.current, model.pointer());

        assert!(output().contains(model.pointer()));
        assert_eq!(model.pointer().x, 1919.0);
    }

    /// A window-sized rectangle inside the one output, well clear of its edges,
    /// so a limit to it is what stops the pointer rather than the display is.
    fn window() -> Rect {
        rect(400, 300, 600, 400)
    }

    #[test]
    fn a_locked_pointer_does_not_move_at_all() {
        let pointer = SharedPointer::new(vec![output()]);
        let resting = pointer.position();

        assert!(
            pointer.limit(Some(PointerLimit::Locked)).is_none(),
            "locking the pointer where it already stands moves it nowhere"
        );
        assert!(pointer.move_by(120.0, -80.0).is_none());
        assert!(pointer.set_absolute(10.0, 10.0).is_none());
        assert_eq!(pointer.position(), resting);

        let freed = pointer
            .limit(None)
            .map_or(pointer.position(), |moved| moved.current);
        assert_eq!(freed, resting, "taking the lock back moves nothing either");
        assert!(
            pointer.move_by(120.0, -80.0).is_some(),
            "the hand reaches the pointer again once nothing holds it"
        );
    }

    #[test]
    fn a_pointer_put_back_and_locked_stands_exactly_where_it_was_put() {
        let pointer = SharedPointer::new(vec![output()]);
        let _ = pointer.set_absolute(700.0, 500.0);
        let moved = pointer
            .place_and_lock(300.0, 200.0)
            .expect("putting the pointer somewhere else moves it");
        assert_eq!(moved.current, pt(300.0, 200.0));
        assert!(
            pointer.move_by(40.0, -25.0).is_none(),
            "the hand moved a pointer that was put back and locked"
        );
        assert_eq!(pointer.position(), pt(300.0, 200.0));
        assert!(
            pointer.place_and_lock(300.0, 200.0).is_none(),
            "putting a locked pointer back where it stands moved it"
        );
        assert!(
            pointer.limit(Some(PointerLimit::Locked)).is_none(),
            "the pointer was not already locked"
        );
        assert!(pointer.limit(None).is_none());
        assert!(
            pointer.move_by(40.0, -25.0).is_some(),
            "the hand reaches the pointer again once the lock is let go"
        );
    }

    #[test]
    fn a_confined_pointer_slides_along_the_edge_it_is_pushed_against() {
        let pointer = SharedPointer::new(vec![output()]);
        let _ = pointer.set_absolute(500.0, 400.0);
        assert!(pointer
            .limit(Some(PointerLimit::Confined(
                PointerRegion::inside(window())
            )))
            .is_none());

        // Diagonally out through the top-left corner: the pointer has to end up
        // on the corner rather than stop where it stood, or a hand pushing into
        // a corner could not travel along either edge that meets there.
        pointer.move_by(-4000.0, -4000.0);
        assert_eq!(pointer.position(), pt(400.0, 300.0));

        pointer.move_by(-4000.0, 250.0);
        assert_eq!(pointer.position(), pt(400.0, 550.0));

        pointer.move_by(4000.0, 4000.0);
        assert_eq!(
            pointer.position(),
            pt(999.0, 699.0),
            "the far edges of the region are its last pixel, exactly as a display's are"
        );
    }

    #[test]
    fn a_confinement_arriving_around_a_pointer_outside_it_draws_the_pointer_in() {
        let pointer = SharedPointer::new(vec![output()]);
        let _ = pointer.set_absolute(1500.0, 900.0);

        let drawn_in = pointer
            .limit(Some(PointerLimit::Confined(
                PointerRegion::inside(window()),
            )))
            .expect("a pointer standing outside the new region has to be moved into it");

        assert_eq!(drawn_in.previous, pt(1500.0, 900.0));
        assert_eq!(drawn_in.current, pt(999.0, 699.0));
        assert!(window().contains(pointer.position()));
    }

    #[test]
    fn a_region_a_client_cut_a_hole_in_keeps_the_pointer_out_of_the_hole() {
        let hole = rect(600, 300, 100, 400);
        let pointer = SharedPointer::new(vec![output()]);
        let _ = pointer.set_absolute(500.0, 400.0);
        assert!(pointer
            .limit(Some(PointerLimit::Confined(PointerRegion::new(
                vec![window()],
                vec![hole],
            ))))
            .is_none());

        pointer.move_by(150.0, 0.0);
        assert_eq!(
            pointer.position(),
            pt(500.0, 400.0),
            "there is no edge to slide along inside a hole, so the motion is refused whole"
        );
        pointer.move_by(0.0, 100.0);
        assert_eq!(
            pointer.position(),
            pt(500.0, 500.0),
            "a motion that stays out of the hole is still the hand's to make"
        );
    }

    #[test]
    fn an_empty_region_holds_the_pointer_where_it_stands() {
        let pointer = SharedPointer::new(vec![output()]);
        let resting = pointer.position();
        assert!(pointer
            .limit(Some(PointerLimit::Confined(PointerRegion::default())))
            .is_none());

        assert!(pointer.move_by(50.0, 50.0).is_none());
        assert_eq!(pointer.position(), resting);
    }

    #[test]
    fn unplugging_a_display_wins_over_what_a_client_holds_the_pointer_to() {
        let pointer = SharedPointer::new(vec![output(), second_output()]);
        let _ = pointer.set_absolute(2500.0, 500.0);
        assert!(pointer.limit(Some(PointerLimit::Locked)).is_none());

        let _ = pointer.reconfigure_outputs(vec![output()]);

        assert!(
            output().contains(pointer.position()),
            "a locked pointer on a display that is gone would be drawn nowhere"
        );
    }

    seeddesk_proptest::proptest! {
        #[test]
        fn pointer_is_always_on_an_output(dx in -100_000.0f64..100_000.0, dy in -100_000.0f64..100_000.0) {
            let outputs = vec![output(), rect(1920, 200, 1280, 1024)];
            let mut model = CompositorModel::new(outputs.clone());
            model.move_pointer(dx, dy);
            prop_assert!(outputs.iter().copied().any(|rect| rect.contains(model.pointer())));
        }

        #[test]
        fn non_finite_motion_is_ignored(value in prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY)]) {
            let mut model = CompositorModel::new(vec![output()]);
            let before = model.pointer();
            prop_assert!(!model.move_pointer(value, 1.0));
            prop_assert_eq!(model.pointer(), before);
        }

        #[test]
        fn arbitrary_lifecycle_events_preserve_readiness_invariants(
            events in prop::collection::vec((0u8..6, 0usize..4), 0..256)
        ) {
            let outputs = vec![output(), second_output()];
            let mut model = CompositorModel::new(outputs);
            for (event, output_index) in events {
                match event {
                    0 => { model.activate(); }
                    1 => { model.deactivate(); }
                    2 => model.frame_submitted(output_index),
                    3 => model.page_flip_completed(output_index),
                    4 => { model.move_pointer(1.0, -1.0); }
                    _ => { model.stop(); }
                }
                if model.ready() {
                    prop_assert_eq!(model.session, SessionState::Active);
                    prop_assert!(!model.completed.is_empty());
                    prop_assert!(model.completed.iter().all(|completed| *completed));
                }
                if model.session != SessionState::Active {
                    prop_assert!(!model.may_submit_frame());
                }
            }
        }
    }
}
