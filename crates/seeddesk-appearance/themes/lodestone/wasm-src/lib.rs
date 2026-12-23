//! Compiled `#![no_std]` WebAssembly world module for the Lodestone theme.
//!
//! Every ordinary window is a bar magnet: its north pole sits just outside
//! one margin and its south pole just outside the opposite one ([`field`]).
//! Behind the windows lies smoky glass strewn with iron filings that turn
//! along the field: the theme's `living_background` material draws them per
//! display pixel from the poles this module hands it in a data texture.
//! Over that the module draws what the field does ([`paint`]): glowing flux
//! ribbons traced from every pole, the enamelled pole caps, and seven brass
//! compass probes whose needles point along the field where they stand.
//!
//! It moves only when windows do, so it never asks for a frame: every step
//! leaves the world idle. The ribbons of a display are traced again only when
//! its poles moved, so a frame that redraws a display whose windows stand
//! still costs no tracing. It draws on `Background` only, keeps its still
//! picture under Reduce motion and draws nothing under High contrast or with
//! screen effects off.

#![no_std]

mod field;
mod paint;

use field::{Dipoles, Ribbons, Scratch, MAX_DIPOLES};
use seeddesk_theme_sdk::{
    accessibility, scale_factor, set_idle, viewport_origin, viewport_size, windows,
    write_data_texture, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// The most displays with a field of their own. A display beyond these shows
/// the bare glass the desktop draws rather than taking another's place: the
/// host never says that a display is gone, and one that stands still draws
/// nothing, so no cabinet is taken from a display only for being quiet.
pub(crate) const CABINETS: usize = 8;
/// How far a picture's edges may lie from a display's last ones and still be
/// that display: at a fractional scale one is exact and the other whole.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;
/// A smaller display has no room for the instruments, and a larger one than
/// any there is would only be a mistake.
const LEAST_DISPLAY: [f32; 2] = [640.0, 360.0];
const MOST_DISPLAY: f32 = 65_536.0;
/// The data texture the material reads its poles from: one row of
/// [`MAX_DIPOLES`] texels per cabinet.
const POLE_SLOT: u32 = 0;
const POLE_TEXELS: usize = MAX_DIPOLES * CABINETS;

/// `[x, y, width, height]` in the session's logical pixels.
type Extent = [f32; 4];

fn bounds_match(a: Extent, b: Extent) -> bool {
    a.iter()
        .zip(&b)
        .all(|(a, b)| (a - b).abs() <= BOUNDS_TOLERANCE_PX)
}

fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// One display's field and what was traced in it.
struct Cabinet {
    bound: bool,
    output_id: u32,
    bounds: Extent,
    scale: f32,
    /// The poles its row of the data texture holds, and whether that row
    /// still has to be handed to the host.
    poles: Dipoles,
    row_dirty: bool,
    ribbons: Ribbons,
}

impl Cabinet {
    const EMPTY: Self = Self {
        bound: false,
        output_id: 0,
        bounds: [0.0; 4],
        scale: 0.0,
        poles: Dipoles::NONE,
        row_dirty: false,
        ribbons: Ribbons::NONE,
    };

    fn home(&mut self, output_id: u32, bounds: Extent, scale: f32) {
        self.bound = true;
        self.output_id = output_id;
        self.bounds = bounds;
        self.scale = scale;
        self.poles = Dipoles::NONE;
        self.row_dirty = true;
        self.ribbons.forget();
    }
}

struct World {
    cabinets: [Cabinet; CABINETS],
    /// Every cabinet's poles as the material reads them.
    texels: [[f32; 4]; POLE_TEXELS],
    scratch: Scratch,
}

impl World {
    const fn new() -> Self {
        Self {
            cabinets: [Cabinet::EMPTY; CABINETS],
            texels: [[0.0; 4]; POLE_TEXELS],
            scratch: Scratch::NEW,
        }
    }

    /// The cabinet of the display drawn as `output_id` with these bounds, or
    /// none when every cabinet serves a display that may still be there.
    ///
    /// Two displays show the same picture or none of each other's, so a
    /// display drawn where another one's cabinet stood, partly or with other
    /// bounds, lies over a display that is gone: that cabinet is released,
    /// and the first such goes on with this display. Otherwise a display
    /// keeps its own cabinet, also as it moves; a mirror of the same size and
    /// scale shares it; and a new one takes a free cabinet. No cabinet is
    /// ever taken from a display that may still be there.
    fn claim(&mut self, output_id: u32, bounds: Extent, scale: f32) -> Option<usize> {
        let cabinets = &mut self.cabinets;
        let own = cabinets
            .iter()
            .position(|c| c.bound && c.output_id == output_id);
        let mirrors = |c: &Cabinet| {
            c.bound && bounds_match(c.bounds, bounds) && (c.scale - scale).abs() <= 0.001
        };
        if own.is_none() {
            if let Some(same) = cabinets.iter().position(mirrors) {
                return Some(same);
            }
        }
        let mut inherited = None;
        for (index, cabinet) in cabinets.iter_mut().enumerate() {
            let beneath = cabinet.bound
                && Some(index) != own
                && !bounds_match(cabinet.bounds, bounds)
                && overlap(cabinet.bounds, bounds);
            if beneath {
                cabinet.bound = false;
                inherited = inherited.or(Some(index));
            }
        }
        let index = match own {
            Some(own) => {
                if !bounds_match(cabinets[own].bounds, bounds) {
                    cabinets[own].home(output_id, bounds, scale);
                }
                cabinets[own].bounds = bounds;
                cabinets[own].scale = scale;
                return Some(own);
            }
            None => inherited.or_else(|| cabinets.iter().position(|c| !c.bound))?,
        };
        cabinets[index].home(output_id, bounds, scale);
        Some(index)
    }

    fn render(&mut self, output_id: u32, bounds: Extent, scale: f32) {
        let Some(index) = self.claim(output_id, bounds, scale) else {
            return;
        };
        let [x, y, width, height] = bounds;
        let poles = Dipoles::of_windows(windows(), [x, y], [width, height]);
        let cabinet = &mut self.cabinets[index];
        if cabinet.poles != poles {
            cabinet.poles = poles;
            cabinet.row_dirty = true;
        }
        cabinet
            .ribbons
            .follow(&poles, [width, height], scale, &mut self.scratch);
        if cabinet.row_dirty {
            let row = &mut self.texels[index * MAX_DIPOLES..(index + 1) * MAX_DIPOLES];
            row.copy_from_slice(&poles.texels());
            let written = write_data_texture(
                POLE_SLOT,
                MAX_DIPOLES as u32,
                CABINETS as u32,
                self.texels.as_flattened(),
            );
            cabinet.row_dirty = written.is_err();
        }
        paint::draw(
            &cabinet.poles,
            &cabinet.ribbons,
            index,
            [width, height],
            scale,
        );
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

/// Windows move the poles by themselves, and every step is followed by a
/// picture of each display, so a step has nothing to do but sleep.
fn step() {
    set_idle();
}

fn render(output_id: u32) {
    let shown = accessibility();
    if shown.high_contrast || shown.screen_effects_off {
        return;
    }
    let [x, y] = viewport_origin();
    let [width, height] = viewport_size();
    let scale = scale_factor();
    let finite = [x, y, width, height, scale].iter().all(|v| v.is_finite());
    let sized = (LEAST_DISPLAY[0]..=MOST_DISPLAY).contains(&width)
        && (LEAST_DISPLAY[1]..=MOST_DISPLAY).contains(&height);
    if !finite || !sized || scale <= 0.0 {
        return;
    }
    WORLD.with(|world| world.render(output_id, [x, y, width, height], scale));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
