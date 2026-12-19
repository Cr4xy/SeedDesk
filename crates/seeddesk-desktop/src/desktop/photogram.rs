//! Privacy boundary: only blank sheet specs cross thread boundaries; nothing is written to
//! generation state.
use super::*;
use seeddesk_ui::appearance::{
    motion,
    theme::{self, photogram::Photogram},
};

mod dose;
mod mask;
mod sheet;
mod stock;
#[cfg(test)]
mod tests;

type Image = Arc<RasterImage>;
type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let mut out = a;
    for i in 0..3 {
        out[i] = (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t) as u8;
    }
    out
}

fn image(width: usize, pixels: Vec<Ink>) -> Image {
    let height = (pixels.len() / width) as u32;
    let width = width as u32;
    let pixels = pixels.into_flattened();
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}

struct Studio {
    request: ArtRequest,
    sheets: Vec<sheet::Sheet>,
}

thread_local! {
    static TABLE: RefCell<Option<Studio>> = const { RefCell::new(None) };
    static WORKER: RefCell<ArtWorker<stock::Stock>> = RefCell::default();
}

pub(super) fn preparing() -> bool {
    WORKER.with(|slot| slot.borrow().needed)
}

pub(super) fn retiring() -> bool {
    shown_text::holding() && TABLE.with(|held| held.borrow().is_some())
}

pub(super) fn discard() {
    TABLE.with(|held| *held.borrow_mut() = None);
    WORKER.with(|slot| slot.borrow_mut().discard());
}

// Only sheet widths and the recipe reach the worker, even when a new
// request replaces an old sheet of exactly the same size.
fn cut_stock(widths: Vec<usize>, recipe: &Photogram) -> Vec<stock::Stock> {
    widths
        .into_iter()
        .map(|w| stock::Stock::make(w, *recipe))
        .collect()
}

fn start_stock(
    grids: Vec<OutputGrid>,
    recipe: Photogram,
    delivery: ArtDelivery<stock::Stock>,
) -> bool {
    let widths = grids.into_iter().map(width).collect();
    if cfg!(test) && !doorbell_available() {
        return delivery.supply(cut_stock(widths, &recipe));
    }
    delivery.launch("photogram-stock", widths, recipe, cut_stock)
}

fn width(grid: OutputGrid) -> usize {
    let w = grid.device_offset(grid.output.width);
    let h = grid.device_offset(grid.output.height);
    // Sixteen-row strips, two sheets and one full-span stencil under
    // eight MiB. Leave room for the deckle on smaller screens.
    (w * 3 / 5).min((h - 144) * 3 / 2).min(960) as usize / 48 * 48
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    let theme = theme::current();
    let Some(spec) = theme.photogram.filter(|_| {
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
    for (index, d) in state.displays.iter().enumerate() {
        if d.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let g = OutputGrid::of(state, index);
        let o = g.output;
        if o.width < 640
            || o.height < 360
            || g.scale_percent < 100
            || g.device_offset(o.width.max(o.height)) > MAX_RASTER_IMAGE_EXTENT as i32
            || outputs
                .iter()
                .any(|(_, prev)| SceneRect::from_logical(prev.output).intersects(o))
        {
            continue;
        }
        outputs.push((d.name.clone(), g));
        if outputs.len() == 2 {
            break;
        }
    }
    if outputs.is_empty() {
        discard();
        return;
    }
    let extents: Vec<_> = theme_access::window_extents(state).take(25).collect();
    if extents.len() > 24
        || extents.iter().any(|r| {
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
    TABLE.with(|held| {
        let mut held = held.borrow_mut();
        let request = ArtRequest {
            theme,
            access: state.theme_access.clone(),
            outputs,
        };
        if !held
            .as_ref()
            .is_some_and(|old| old.request.matches(&request))
        {
            *held = None;
            let Some((request, stock)) =
                WORKER.with(|slot| slot.borrow_mut().adopt(request, &spec, start_stock))
            else {
                if preparing() {
                    redraw_motion_in(motion::frame_micros());
                }
                return;
            };
            let sheets = request
                .outputs
                .iter()
                .zip(stock)
                .map(|((_, g), s)| sheet::Sheet::new(*g, s))
                .collect();
            *held = Some(Studio { request, sheets });
        }
        // The carry does not need a wake just to accumulate light. Measure
        // the whole quiet interval at the next composition, including lift.
        let now = seeddesk_core::clock::drawing_monotonic().as_micros() as u64;
        for sheet in &mut held.as_mut().unwrap().sheets {
            if sheet.advance(now, spec, moving, &extents) {
                redraw_motion_in(motion::frame_micros());
            }
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    TABLE.with(|held| {
        let mut held = held.borrow_mut();
        let Some(studio) = held.as_ref() else { return };
        let mut layers = Vec::new();
        for sheet in &studio.sheets {
            sheet.append(&mut layers);
        }
        let bytes = layers.iter().map(|r| r.image.pixels.len()).sum::<usize>();
        if bytes > 8 * 1024 * 1024 || !backgrounds::art_fits(state, 0, layers.len(), bytes) {
            *held = None;
            return;
        }
        let before = state.background.len() as u32;
        for r in &mut layers {
            r.solid_elements_before = before;
        }
        state.background_rasters.extend(layers);
    });
}
