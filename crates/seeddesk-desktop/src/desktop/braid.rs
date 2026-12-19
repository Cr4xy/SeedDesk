//! Only the final, public composition may thread the loom. No input handler,
//! timer or worker participates. Nothing here is serialized or restored.
use super::*;
use seeddesk_ui::appearance::theme::{self, braid::Braid};
use std::hash::{Hash, Hasher};

mod paint;
#[cfg(test)]
mod tests;
mod word;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_OUTPUTS: usize = 2;
const MAX_WINDOWS: usize = word::STRANDS * MAX_OUTPUTS;

struct Pull {
    key: theme_access::DragKey,
    fixed: Vec<Rect>,
    sweep: word::Sweep,
}

struct Loom {
    grid: OutputGrid,
    weave: word::Word,
    pull: Option<Pull>,
    // A continuity check for the current anonymous layout. No rectangle
    // survives release. Identical same-frame replacements are indistinguishable.
    layout: Option<u64>,
    paint: paint::Tiles,
}

fn signature(rows: &[Rect]) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for r in rows {
        (r.x, r.y, r.width, r.height).hash(&mut hash);
    }
    hash.finish()
}

impl Loom {
    fn new(grid: OutputGrid, spec: Braid) -> Self {
        Self {
            grid,
            weave: Default::default(),
            pull: None,
            layout: None,
            paint: paint::Tiles::new(grid, spec),
        }
    }

    fn update(
        &mut self,
        extents: &[Rect],
        moving: Option<(theme_access::DragKey, Rect)>,
        layers: &mut Vec<RasterSceneElement>,
    ) -> Option<()> {
        let area = self.grid.output;
        let local = |r: Rect| {
            area.contains(Point {
                x: f64::from(r.x) + f64::from(r.width) * 0.5,
                y: f64::from(r.y) + f64::from(r.height) * 0.5,
            })
        };
        let mut rows = extents
            .iter()
            .copied()
            .filter(|&r| local(r))
            .collect::<Vec<_>>();
        if !(2..=word::STRANDS).contains(&rows.len()) {
            return None;
        }
        rows.sort_unstable_by_key(|r| word::x(*r));
        let layout = signature(&rows);
        if let Some((key, rect)) = moving.filter(|&(_, r)| local(r)) {
            let at = rows.iter().position(|&r| r == rect)?;
            rows.remove(at);
            if !word::separated(&rows) {
                return None;
            }
            let mut pull = if let Some(pull) = self.pull.take() {
                if pull.key != key || pull.fixed != rows {
                    return None;
                }
                pull
            } else {
                if self.layout != Some(layout) {
                    self.weave = Default::default()
                }
                if word::near_neighbour(rect, &rows) {
                    return None;
                }
                Pull {
                    key,
                    fixed: rows.clone(),
                    sweep: word::Sweep::new(rect, at),
                }
            };
            pull.sweep.advance(rect, &rows, &mut self.weave)?;
            rows.insert(pull.sweep.lane, rect);
            self.pull = Some(pull);
        } else {
            if !word::separated(&rows) {
                return None;
            }
            if self.layout != Some(layout) {
                self.weave = Default::default()
            }
            self.pull = None;
        }
        self.layout = Some(layout);
        self.paint.draw(&self.weave, &rows, layers);
        Some(())
    }
}

struct Workbench {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    outputs: Vec<(String, OutputGrid)>,
    looms: Vec<Loom>,
}

thread_local! {
    static DESK: RefCell<Option<Workbench>> = const {RefCell::new(None)};
}

// A selection may otherwise keep the old background when a line changes.
// Retire a woven composition through the same path as a loss of authority.
pub(super) fn retiring() -> bool {
    shown_text::holding() && DESK.with(|held| held.borrow().is_some())
}

pub(super) fn discard() {
    DESK.with(|held| *held.borrow_mut() = None);
}

fn eligible(grid: OutputGrid) -> bool {
    let o = grid.output;
    o.width >= 640
        && o.height >= 360
        && grid.scale_percent >= 100
        && grid.device_offset(o.width.max(o.height)) <= MAX_RASTER_IMAGE_EXTENT as i32
}

pub(super) fn append(state: &mut DesktopState, private: bool) {
    let theme = theme::current();
    let Some(spec) = theme.braid.filter(|_| {
        !private
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let mut outputs: Vec<(String, OutputGrid)> = Vec::new();
    for (index, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        if !eligible(grid)
            || outputs
                .iter()
                .any(|(_, g)| SceneRect::from_logical(g.output).intersects(grid.output))
        {
            continue;
        }
        outputs.push((display.name.clone(), grid));
        if outputs.len() == MAX_OUTPUTS {
            break;
        }
    }
    if outputs.is_empty() {
        discard();
        return;
    }
    let rows = theme_access::window_extents(state)
        .take(MAX_WINDOWS + 1)
        .collect::<Vec<_>>();
    if !(2..=MAX_WINDOWS).contains(&rows.len())
        || rows.iter().any(|r| {
            r.width <= 0
                || r.height <= 0
                || r.x.checked_add(r.width).is_none()
                || r.y.checked_add(r.height).is_none()
        })
    {
        discard();
        return;
    }
    let moving = theme_access::moving_extent(state);
    let mut layers = Vec::new();
    DESK.with(|held| {
        let mut held = held.borrow_mut();
        let mut desk = held
            .take()
            .filter(|old| {
                Arc::ptr_eq(&old.theme, &theme)
                    && old.access == state.theme_access
                    && old.outputs == outputs
            })
            .unwrap_or_else(|| Workbench {
                theme,
                access: state.theme_access.clone(),
                looms: outputs
                    .iter()
                    .map(|&(_, grid)| Loom::new(grid, spec))
                    .collect(),
                outputs,
            });
        for loom in &mut desk.looms {
            if loom.update(&rows, moving, &mut layers).is_none() {
                *loom = Loom::new(loom.grid, spec);
            }
        }
        if !layers.is_empty() && fits(state, &layers) {
            let before = state.background.len() as u32;
            for layer in &mut layers {
                layer.solid_elements_before = before;
            }
            state.background_rasters.extend(layers);
            *held = Some(desk);
        }
    });
}

fn fits(state: &DesktopState, layers: &[RasterSceneElement]) -> bool {
    let bytes = layers.iter().map(|r| r.image.pixels.len()).sum::<usize>();
    bytes <= MAX_BYTES && backgrounds::art_fits(state, 0, layers.len(), bytes)
}
