//! Logs SceneRungs degradations (with drawn vs refused-above costs) so label-shedding isn't silent;
//! stays silent when running at full detail.
//! Rate-limited to one line per RUNG_LINE_INTERVAL (counting intermediate transitions) because an
//! open Start menu on a high-scale display re-walks the ladder on every event.

use super::*;
use std::time::{Duration, Instant};

pub(super) const RUNG_LINE_INTERVAL: Duration = Duration::from_secs(30);

/// What one candidate hands the broker, measured exactly as
/// [`composition_fits`] judges it: the visible and capture compositions with
/// the desktop's own art beneath them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SceneCost {
    /// Primitives the busiest display is handed by the heavier of the two
    /// compositions, against [`SCENE_ELEMENT_BUDGET`].
    pub(super) busiest: usize,
    /// Elements of both compositions and the background across the whole
    /// desktop, against [`DESKTOP_SCENE_ELEMENT_BUDGET`].
    pub(super) elements: usize,
    /// Raster placements of the heavier composition, against
    /// [`MAX_RASTER_SCENE_ELEMENTS`].
    pub(super) rasters: usize,
    /// Decoded raster bytes of both compositions, against
    /// [`MAX_DESKTOP_RASTER_BYTES`].
    pub(super) raster_bytes: usize,
}

impl SceneCost {
    pub(super) fn of(
        scene: &SceneComposition,
        capture_scene: &SceneComposition,
        background: &[SolidSceneElement],
        outputs: &[Rect],
    ) -> Self {
        let busiest = |composition: &SceneComposition| {
            busiest_display_primitives(
                &composition.elements,
                &composition.rasters_as_protocol(),
                background,
                &[],
                outputs,
            )
        };
        Self {
            busiest: busiest(scene).max(busiest(capture_scene)),
            elements: scene
                .len()
                .saturating_add(capture_scene.len())
                .saturating_add(background.len()),
            rasters: scene.rasters.len().max(capture_scene.rasters.len()),
            raster_bytes: scene
                .raster_bytes()
                .saturating_add(capture_scene.raster_bytes()),
        }
    }

    pub(super) const fn fits(self) -> bool {
        self.elements_fit() && self.rasters_fit()
    }

    pub(super) const fn elements_fit(self) -> bool {
        self.busiest <= SCENE_ELEMENT_BUDGET && self.elements <= DESKTOP_SCENE_ELEMENT_BUDGET
    }

    pub(super) const fn rasters_fit(self) -> bool {
        self.rasters <= MAX_RASTER_SCENE_ELEMENTS && self.raster_bytes <= MAX_DESKTOP_RASTER_BYTES
    }

    fn fields(self, prefix: &str) -> String {
        format!(
            "{prefix}_busiest={} {prefix}_elements={} {prefix}_rasters={} {prefix}_raster_bytes={}",
            self.busiest, self.elements, self.rasters, self.raster_bytes
        )
    }
}

#[derive(Debug)]
pub(super) struct RungJournal {
    seen: SceneDetail,
    written_at: Option<Instant>,
    unwritten: u32,
}

impl RungJournal {
    pub(super) const fn new() -> Self {
        Self {
            seen: SceneRungs::TOP.standing,
            written_at: None,
            unwritten: 0,
        }
    }

    /// A composition drawn at `standing` at `now`: the number of changes a
    /// line written now stands for, or nothing when none is due.
    pub(super) fn note(&mut self, standing: SceneDetail, now: Instant) -> Option<u32> {
        if standing != self.seen {
            self.seen = standing;
            self.unwritten = self.unwritten.saturating_add(1);
        }
        if self.unwritten == 0
            || self
                .written_at
                .is_some_and(|at| now.saturating_duration_since(at) < RUNG_LINE_INTERVAL)
        {
            return None;
        }
        self.written_at = Some(now);
        Some(std::mem::take(&mut self.unwritten))
    }
}

thread_local! {
    static RUNG_JOURNAL: RefCell<RungJournal> = const { RefCell::new(RungJournal::new()) };
}

/// The line naming `rungs`, which `changes` changes of rung led to, drawn as
/// `drawn` costs after the rung above it was refused at `refused`.
pub(super) fn rung_line(
    rungs: SceneRungs,
    changes: u32,
    drawn: SceneCost,
    refused: Option<(SceneDetail, SceneCost)>,
) -> String {
    let refused = refused
        .map(|(rung, cost)| format!(" refused={rung:?} {}", cost.fields("refused")))
        .unwrap_or_default();
    format!(
        "shell_scene_detail rung={:?} moving_rung={:?} moving_chrome={:?} changes={changes} {} \
         busiest_budget={SCENE_ELEMENT_BUDGET} elements_budget={DESKTOP_SCENE_ELEMENT_BUDGET} \
         rasters_budget={MAX_RASTER_SCENE_ELEMENTS} raster_bytes_budget={MAX_DESKTOP_RASTER_BYTES}\
         {refused}",
        rungs.standing,
        rungs.moving,
        rungs.chrome,
        drawn.fields("drawn"),
    )
}

/// Tells the journal of the composition [`refresh_scene`] settled on, when
/// a line is due: `measure` is asked only then.
pub(super) fn journal_rung(
    rungs: SceneRungs,
    refused: Option<(SceneDetail, SceneCost)>,
    measure: impl FnOnce() -> SceneCost,
) {
    let now = seeddesk_core::clock::behaviour();
    let Some(changes) = RUNG_JOURNAL.with(|journal| journal.borrow_mut().note(rungs.standing, now))
    else {
        return;
    };
    eprintln!("{}", rung_line(rungs, changes, measure(), refused));
}
