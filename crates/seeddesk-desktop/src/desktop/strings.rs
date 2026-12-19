//! A passive desktop zither. Only a continuous, permitted drag can pick
//! the wires. Nothing is enqueued between compositions.

use super::*;
use resonance::{Bank, Pick, Pluck, Shape, BEND, FIRST, LAST, LENGTH, TOP};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        strings::{Material, Strings},
    },
};
use std::sync::mpsc;

mod paint;
mod resonance;
#[cfg(test)]
mod tests;

const MAX_FRAME_ATTACKS: usize = 8;
const MAX_ATTACKS_PER_SECOND: usize = 16;

fn clock_micros() -> u64 {
    // Drags deliver pointer motion between frame wakes, when motion_clock()
    // stands still. Measure every drag sample and ring against the monotonic
    // drawing clock instead.
    seeddesk_core::clock::drawing_monotonic().as_micros() as u64
}

/// Drawing units relative to the centre of each output. The device scale
/// cap also bounds the native ornaments and moving wire strips on large TVs.
#[derive(Clone, Copy)]
struct Layout {
    grid: OutputGrid,
    scale: f32,
    left: f32,
    top: f32,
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
            left: o.width as f32 * 0.5 - 640. * scale,
            top: o.height as f32 * 0.5 - 360. * scale,
        }
    }

    fn pick(self, corner: Rect, obstacles: &[Rect]) -> Option<Pick> {
        let o = self.grid.output;
        let x = |v: i32| ((v - o.x) as f32 - self.left) / self.scale;
        let y = |v: i32| ((v - o.y) as f32 - self.top) / self.scale;
        // Require the playing area to be clear of every other window,
        // regardless of stacking. A crossing behind a cover is never heard.
        if obstacles.iter().any(|r| {
            x(r.x) < LAST + BEND
                && x(r.right()) > FIRST - BEND
                && y(r.y) < TOP + LENGTH
                && y(r.bottom()) > TOP
        }) {
            return None;
        }
        Some(Pick {
            x: x(corner.right()),
            fraction: (y(corner.bottom()) - TOP) / LENGTH,
        })
    }
}

struct Board {
    layout: Layout,
    bank: Bank,
    wood: Vec<RasterSceneElement>,
    wires: Vec<(Shape, RasterSceneElement)>,
}

impl Board {
    fn new(grid: OutputGrid, spec: &Strings) -> Self {
        let layout = Layout::new(grid);
        let mut board = Self {
            layout,
            bank: Bank::default(),
            wood: paint::case(layout, spec),
            wires: Vec::new(),
        };
        board.advance(spec, 0, None);
        board
    }

    fn advance(&mut self, spec: &Strings, now: u64, pick: Option<Pick>) -> Vec<Pluck> {
        let notes = self.bank.sweep(spec, now, pick);
        for i in 0..spec.tuning.len() {
            let x = resonance::position(spec.tuning.len(), i);
            let shape = self.bank.shape(i, x, now);
            if self.wires.get(i).is_some_and(|(old, _)| *old == shape) {
                continue;
            }
            let layer = paint::wire(self.layout, spec, x, shape, i);
            if let Some(slot) = self.wires.get_mut(i) {
                *slot = (shape, layer);
            } else {
                self.wires.push((shape, layer));
            }
        }
        notes
    }
}

#[derive(PartialEq, Eq)]
struct Drag {
    key: theme_access::DragKey,
    obstacles: Vec<Rect>,
}

// This key never crosses the worker boundary. Even if the same outputs
// return, a revoked or superseded request cannot be adopted later.
#[derive(Clone)]
struct Request {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    outputs: Vec<(String, OutputGrid)>,
}

impl Request {
    fn matches(&self, current: &Self) -> bool {
        Arc::ptr_eq(&self.theme, &current.theme)
            && self.access == current.access
            && self.outputs == current.outputs
    }
}

struct Instrument {
    request: Request,
    boards: Vec<Board>,
    drag: Option<Drag>,
    /// Admission times only. The sound host also refuses busy workers.
    attacks: std::collections::VecDeque<u64>,
}

impl Instrument {
    fn next_frame(&self) -> Option<u64> {
        self.boards
            .iter()
            .any(|b| b.bank.active())
            .then(visual::motion::frame_micros)
    }
}

type Delivery = mpsc::SyncSender<Vec<Board>>;

struct Pending {
    request: Option<Request>,
    // A superseded request can still occupy the only worker slot while
    // the current composition waits for a replacement.
    needed: bool,
    result: mpsc::Receiver<Vec<Board>>,
}

fn cabinets(grids: Vec<OutputGrid>, spec: &Strings) -> Vec<Board> {
    grids
        .into_iter()
        .map(|grid| Board::new(grid, spec))
        .collect()
}

fn launch(grids: Vec<OutputGrid>, spec: Strings, send: Delivery) -> bool {
    std::thread::Builder::new()
        .name("soundboard-art".into())
        .spawn(move || {
            if send.send(cabinets(grids, &spec)).is_ok() {
                ring_doorbell();
            }
        })
        .is_ok()
}

// The test gallery takes one frame without a broker. Supply identical
// finished pixels to that frame without depending on thread scheduling.
fn prepare(grids: Vec<OutputGrid>, spec: Strings, send: Delivery) -> bool {
    if cfg!(test) && !doorbell_available() {
        return send.send(cabinets(grids, &spec)).is_ok();
    }
    launch(grids, spec, send)
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static INSTRUMENT: RefCell<Option<Instrument>> = const { RefCell::new(None) };
}

pub(super) fn preparing() -> bool {
    PENDING.with(|slot| slot.borrow().as_ref().is_some_and(|task| task.needed))
}

// Keep a superseded worker in the single slot until it finishes. Even a
// burst of display changes cannot start parallel preparations.
fn discard() {
    INSTRUMENT.with(|held| held.borrow_mut().take());
    PENDING.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(task) = slot.as_mut() {
            task.request = None;
            task.needed = false;
            if !matches!(task.result.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                *slot = None;
            }
        }
    });
}

fn ready(
    request: Request,
    spec: &Strings,
    start: impl FnOnce(Vec<OutputGrid>, Strings, Delivery) -> bool,
) -> Option<Instrument> {
    PENDING.with(|slot| {
        let mut slot = slot.borrow_mut();
        let mut start = Some(start);
        loop {
            if slot.is_none() {
                let grids = request.outputs.iter().map(|(_, grid)| *grid).collect();
                let (send, result) = mpsc::sync_channel(1);
                if !start.take()?(grids, spec.clone(), send) {
                    return None;
                }
                *slot = Some(Pending {
                    request: Some(request.clone()),
                    needed: true,
                    result,
                });
            }
            let task = slot.as_mut()?;
            if !task
                .request
                .as_ref()
                .is_some_and(|key| key.matches(&request))
            {
                task.request = None;
            }
            match task.result.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {
                    task.needed = true;
                    // A motion wake also prevents unchanged-scene reuse
                    // from swallowing the completion doorbell.
                    redraw_motion_in(visual::motion::frame_micros());
                    return None;
                }
                Ok(boards) if task.request.is_some() => {
                    *slot = None;
                    return Some(Instrument {
                        request,
                        boards,
                        drag: None,
                        attacks: Default::default(),
                    });
                }
                Err(mpsc::TryRecvError::Disconnected) if task.request.is_some() => {
                    *slot = None;
                    return None;
                }
                _ => *slot = None,
            }
        }
    })
}

pub(super) fn forget_contact() {
    INSTRUMENT.with(|held| {
        if let Some(instrument) = held.borrow_mut().as_mut() {
            instrument.drag = None;
            for board in &mut instrument.boards {
                board.bank.release_pick();
            }
        }
    });
}

pub(super) fn advance(state: &DesktopState, private: bool) -> Vec<Pluck> {
    advance_with(state, private, prepare)
}

fn advance_with(
    state: &DesktopState,
    private: bool,
    start: impl FnOnce(Vec<OutputGrid>, Strings, Delivery) -> bool,
) -> Vec<Pluck> {
    let theme = theme::current();
    let Some(spec) = theme.strings.as_ref().filter(|_| {
        !private
            && state.appearance.held_desktop_frame.is_none()
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return Vec::new();
    };
    let now = clock_micros();
    let mut obstacles = theme_access::window_extents(state)
        .take(25)
        .collect::<Vec<_>>();
    if obstacles.len() > 24 {
        discard();
        return Vec::new();
    }
    let mut outputs = Vec::new();
    for (index, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        let o = grid.output;
        let w = grid.device_offset(o.width);
        let h = grid.device_offset(o.height);
        if o.width < 640
            || o.height < 360
            || w.max(h) > MAX_RASTER_IMAGE_EXTENT as i32
            || w as usize * h as usize > MAX_RASTER_IMAGE_PIXELS
        {
            continue;
        }
        outputs.push((display.name.clone(), grid));
        if outputs.len() == 2 {
            break;
        }
    }
    if outputs.is_empty() {
        discard();
        return Vec::new();
    }
    let request = Request {
        theme: theme.clone(),
        access: state.theme_access.clone(),
        outputs,
    };
    INSTRUMENT.with(|held| {
        let mut held = held.borrow_mut();
        if !held
            .as_ref()
            .is_some_and(|old| old.request.matches(&request))
        {
            *held = ready(request, spec, start);
        }
        let Some(instrument) = held.as_mut() else {
            return Vec::new();
        };
        // A newly admitted instrument starts with no previous sample.
        let moving = if shown_text::holding() || theme_audio_policy::paused(state) {
            None
        } else {
            theme_access::moving_extent(state)
        };
        let drag = moving.map(|(key, _)| {
            obstacles.remove(key.index);
            Drag { key, obstacles }
        });

        let mut notes = Vec::new();
        for board in &mut instrument.boards {
            if instrument.drag != drag {
                board.bank.release_pick();
            }
            let pick = drag
                .as_ref()
                .zip(moving)
                .and_then(|(drag, (_, corner))| board.layout.pick(corner, &drag.obstacles));
            notes.extend(board.advance(spec, now, pick));
        }
        if let Some(delay) = instrument.next_frame() {
            redraw_motion_in(delay);
        }
        instrument.drag = drag;
        notes
    })
}

pub(super) fn append(state: &mut DesktopState, notes: Vec<Pluck>) {
    INSTRUMENT.with(|held| {
        let mut held = held.borrow_mut();
        let Some(instrument) = held.as_mut() else {
            return;
        };
        let layers = instrument.boards.iter().flat_map(|board| {
            board
                .wires
                .iter()
                .map(|(_, layer)| layer)
                .chain(&board.wood)
        });
        if !backgrounds::append_layers(state, layers) {
            *held = None;
            return;
        }

        let gain = instrument.request.theme.strings.as_ref().unwrap().gain;
        if notes.is_empty()
            || gain == 0
            || !visual::event_sounds()
            || theme_audio_policy::paused(state)
            || crate::sound::reading().is_some_and(|sink| sink.muted || sink.percent == 0)
        {
            return;
        }
        let now = clock_micros();
        instrument
            .attacks
            .retain(|t| now.saturating_sub(*t) < 1_000_000);
        for note in notes.into_iter().take(MAX_FRAME_ATTACKS) {
            if instrument.attacks.len() >= MAX_ATTACKS_PER_SECOND {
                break;
            }
            instrument.attacks.push_back(now);
            crate::sound::play_theme(note.name(), note.sound(gain), Default::default());
        }
    });
}
