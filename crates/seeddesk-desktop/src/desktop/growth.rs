//! A finite, permission-bound orchard. Keep the plant and its artwork in
//! the generation. The broker sees ordinary, passive background rasters.

use super::*;
use model::{Sky, Tree, V};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{self, growth::Growth},
};

use std::sync::{mpsc, Weak};

mod model;
mod paint;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
struct Layout {
    grid: OutputGrid,
    scale: f32,
    origin: V,
}

impl Layout {
    fn new(grid: OutputGrid) -> Self {
        let o = grid.output;
        let scale = (o.width as f32 / 1280.)
            .min(o.height as f32 / 720.)
            .min(2. / grid.scale());
        Self {
            grid,
            scale,
            origin: V(
                o.width as f32 * 0.5 - 640. * scale,
                o.height as f32 * 0.5 - 360. * scale,
            ),
        }
    }

    fn local(self, x: f32, y: f32) -> V {
        V(
            (x - self.origin.0) / self.scale,
            (y - self.origin.1) / self.scale,
        )
    }

    fn sky(self, state: &DesktopState) -> Option<Sky> {
        let mut sky = Sky::clear();
        let o = self.grid.output;
        for (i, r) in theme_access::window_extents(state).take(25).enumerate() {
            if i == 24 {
                return None;
            }
            let lo = self.local(r.x as f32 - o.x as f32, r.y as f32 - o.y as f32);
            let hi = self.local(
                r.right() as f32 - o.x as f32,
                r.bottom() as f32 - o.y as f32,
            );
            if r.bottom() > o.y && r.y < o.bottom() {
                // Skylight enters at the top of the output, even when the
                // drawing frame is centred on a portrait display.
                sky.cover(V(lo.0, lo.1.max(0.)), V(hi.0, hi.1.max(1.)));
            }
        }
        Some(sky)
    }
}

// Only the output grid and declarative spec cross into preparation.
// Keep the grant, display name, theme and all light samples here.
#[derive(Clone)]
struct Request {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    display: String,
    grid: OutputGrid,
}

impl Request {
    fn matches(&self, other: &Self) -> bool {
        self.grid == other.grid
            && self.display == other.display
            && Arc::ptr_eq(&self.theme, &other.theme)
            && self.access == other.access
    }
}

type Shoots = Vec<(u64, RasterSceneElement)>;

struct Art {
    panes: Vec<[u8; 4]>,
    planter: RasterSceneElement,
    shoots: Shoots,
}

fn trained(layout: Layout, spec: &Growth) -> Shoots {
    let tree = Tree::new(spec, 0);
    let mut shoots = Vec::with_capacity(model::MAX_NODES);
    for (index, &node) in tree.nodes.iter().enumerate() {
        let layer = paint::shoot(layout, spec, index, tree.start(node), node);
        shoots.push((node.age, layer));
    }
    shoots
}

fn paint_art(grid: OutputGrid, spec: &Growth) -> Art {
    let layout = Layout::new(grid);
    Art {
        panes: paint::panes(layout, spec),
        planter: paint::planter(layout, spec),
        shoots: trained(layout, spec),
    }
}

struct Orchard {
    request: Request,
    layout: Layout,
    tree: Tree,
    active: bool,
    panes: Vec<[u8; 4]>,
    glass: Option<(u64, RasterSceneElement)>,
    planter: RasterSceneElement,
    shoots: Shoots,
}

impl Orchard {
    fn layers(&self) -> impl Iterator<Item = &RasterSceneElement> + Clone {
        self.shoots
            .iter()
            .rev()
            .map(|(_, layer)| layer)
            .chain([&self.planter])
            .chain(self.glass.iter().map(|(_, layer)| layer))
    }

    fn grow(&mut self, now: u64, sky: &Sky, spec: &Growth) -> bool {
        let signature = sky.signature();
        if self.glass.as_ref().is_none_or(|(id, _)| *id != signature) {
            self.glass = Some((signature, paint::glass(self.layout, spec, &self.panes, sky)));
        }
        let active = self.tree.advance(now, sky, spec);
        // Flush one frame's live joints (8 for Orangery, up to 15), or resolve the full graph on a
        // long jump; paint backlog parents before children without removing established or partial
        // wood.
        let ages = 1 + model::RIPEN.div_ceil(model::period(spec)) as usize;
        let mut budget = ages * usize::from(spec.leaders);
        for (index, &node) in self.tree.nodes.iter().enumerate() {
            if self
                .shoots
                .get(index)
                .is_some_and(|(age, _)| *age == node.age)
            {
                continue;
            }
            if budget == 0 {
                return true;
            }
            budget -= 1;
            let layer = paint::shoot(self.layout, spec, index, self.tree.start(node), node);
            if let Some(slot) = self.shoots.get_mut(index) {
                *slot = (node.age, layer);
            } else {
                self.shoots.push((node.age, layer));
            }
        }
        active
    }
}

// Dropping the receiver revokes a request immediately, even if work is
// in flight. The weak slot outlives a cancelled request without retaining
// any pixels, display information or authority. Never queue a second job.
struct Pending {
    job: Option<(Request, mpsc::Receiver<Art>)>,
    slot: Weak<()>,
    needed: bool,
}

struct Delivery {
    sender: mpsc::SyncSender<Art>,
    _slot: Arc<()>,
}

impl Delivery {
    fn deliver(self, art: Art) -> bool {
        self.sender.send(art).is_ok()
    }
}

thread_local! {
    static ORCHARD: RefCell<Option<Orchard>> = const { RefCell::new(None) };
    static PENDING: RefCell<Pending> = const { RefCell::new(Pending {
        job: None,
        slot: Weak::new(),
        needed: false,
    }) };
}

fn launch(grid: OutputGrid, spec: Growth, delivery: Delivery) -> bool {
    std::thread::Builder::new()
        .name("growth-art".into())
        .spawn(move || {
            delivery.deliver(paint_art(grid, &spec));
            // A replacement may also have been waiting for this slot.
            ring_doorbell();
        })
        .is_ok()
}

fn prepare(grid: OutputGrid, spec: Growth, delivery: Delivery) -> bool {
    // Single-frame test galleries have no broker doorbell.
    if cfg!(test) && !doorbell_available() {
        return delivery.deliver(paint_art(grid, &spec));
    }
    launch(grid, spec, delivery)
}

pub(super) fn preparing() -> bool {
    PENDING.with(|slot| slot.borrow().needed)
}

pub(super) fn discard() {
    ORCHARD.with(|held| held.borrow_mut().take());
    PENDING.with(|slot| {
        let mut pending = slot.borrow_mut();
        pending.job = None;
        pending.needed = false;
    });
}

fn ready(
    request: Request,
    spec: &Growth,
    start: impl FnOnce(OutputGrid, Growth, Delivery) -> bool,
) -> Option<Orchard> {
    PENDING.with(|slot| {
        let mut pending = slot.borrow_mut();
        pending.needed = false;
        if pending
            .job
            .as_ref()
            .is_some_and(|(old, _)| !old.matches(&request))
        {
            pending.job = None;
        }
        if pending.job.is_none() && pending.slot.strong_count() == 0 {
            let (sender, receiver) = mpsc::sync_channel(1);
            let token = Arc::new(());
            pending.slot = Arc::downgrade(&token);
            let delivery = Delivery {
                sender,
                _slot: token,
            };
            if !start(request.grid, *spec, delivery) {
                return None;
            }
            pending.job = Some((request.clone(), receiver));
        }
        if let Some((_, receiver)) = &pending.job {
            match receiver.try_recv() {
                Ok(art) => {
                    pending.job = None;
                    return Some(Orchard {
                        layout: Layout::new(request.grid),
                        request,
                        tree: Tree::new(spec, motion_clock()),
                        active: false,
                        panes: art.panes,
                        glass: None,
                        planter: art.planter,
                        shoots: art.shoots,
                    });
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    pending.job = None;
                    return None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        // Prevent unchanged-scene reuse from losing the doorbell.
        pending.needed = true;
        redraw_motion_in(visual::motion::frame_micros());
        None
    })
}

/// Let the first held composition remove live art even when a selected
/// line changed. Preserve the actual authority behind the replacement.
pub(super) fn retiring() -> bool {
    shown_text::holding() && ORCHARD.with(|held| held.borrow().is_some())
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    advance_with(state, private, prepare);
}

fn advance_with(
    state: &DesktopState,
    private: bool,
    start: impl FnOnce(OutputGrid, Growth, Delivery) -> bool,
) {
    let theme = theme::current();
    let Some(spec) = theme.growth.filter(|_| {
        !private
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let primary = primary_display(state);
    let Some((display, grid)) = primary
        .into_iter()
        .filter(|&i| i < state.displays.len())
        .chain((0..state.displays.len()).filter(|&i| Some(i) != primary))
        .find_map(|i| {
            let d = &state.displays[i];
            if d.mirror_of.is_some() || !living_background::output_shows_built_in(state, i) {
                return None;
            }
            let grid = OutputGrid::of(state, i);
            let o = grid.output;
            let w = grid.device_offset(o.width);
            let h = grid.device_offset(o.height);
            (o.width >= 640
                && o.height >= 360
                && w.max(h) <= MAX_RASTER_IMAGE_EXTENT as i32
                && w as usize * h as usize <= MAX_RASTER_IMAGE_PIXELS)
                .then_some((&d.name, grid))
        })
    else {
        discard();
        return;
    };
    let layout = Layout::new(grid);
    let Some(sky) = layout.sky(state) else {
        discard();
        return;
    };
    let request = Request {
        theme,
        access: state.theme_access.clone(),
        display: display.clone(),
        grid,
    };
    ORCHARD.with(|held| {
        let mut held = held.borrow_mut();
        if held
            .as_ref()
            .is_none_or(|old| !old.request.matches(&request))
        {
            *held = ready(request, &spec, start);
        }
        if let Some(orchard) = held.as_mut() {
            orchard.active = orchard.grow(motion_clock(), &sky, &spec);
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    ORCHARD.with(|held| {
        let mut held = held.borrow_mut();
        let Some(orchard) = held.as_ref() else {
            return;
        };
        if !backgrounds::append_layers(state, orchard.layers()) {
            *held = None;
            return;
        }
        // Only a successfully admitted tree earns another frame. Asking
        // before the budget check could keep waking for an invisible tree.
        if orchard.active {
            request_wake(
                state,
                visual::motion::frame_micros().max(MIN_DESKTOP_WAKE_MICROS),
            );
        }
    });
}
