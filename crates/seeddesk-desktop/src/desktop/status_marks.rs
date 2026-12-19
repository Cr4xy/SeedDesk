use super::*;
use seeddesk_ui::appearance::icon_set::{Icon, Style as IconStyle};

// Bar status marks come from `seeddesk_ui::appearance::icon_set` on a 16-unit origin-centered
// square grid.
// [`status_mark_runs`] samples each silhouette onto the target device grid for any size and render
// scale.

pub(super) use seeddesk_ui::appearance::icon_set::shell::{STATUS_MARK_HALF, WIRELESS_ARCS};
pub(super) use seeddesk_ui::appearance::icon_set::StatusMark;

/// Samples one mark over device pixels for logical half-extent `half` at `scale_percent`.
/// Re-samples the design grid at the target size so strokes and corners thicken rather than
/// magnifying a fixed bitmap.
pub(super) fn status_mark_runs(
    mark: StatusMark,
    half: i32,
    scale_percent: u32,
) -> Rc<Vec<CoverageRun>> {
    shell_art(ShellArt::StatusMark { mark, half }, scale_percent, || {
        let figure = ink_figure(Icon::Status(mark));
        let unit = half as f32 / STATUS_MARK_HALF;
        icon_runs(half, half, scale_percent, move |dx, dy| {
            unit > 0.0 && figure.covers(dx / unit, dy / unit)
        })
    })
}

// High-scale anti-aliased diagonals (e.g. Bluetooth) emit hundreds of coverage runs and would
// dominate scene element count.
// Image-capable surfaces cache one raster primitive per mark for identical output at lower repaint
// cost; others fall back to runs.

/// One mark packed into a single premultiplied image. `left` and `top` place
/// it in device pixels from the mark's own center.
pub(super) struct MarkRaster {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) image: Arc<RasterImage>,
}

/// Cache key components: mark silhouette, icon style, size, render scale, and colour.
type MarkRasterKey = (StatusMark, IconStyle, i32, u32, [u8; 4]);

/// Every mark image sampled so far. A silhouette that covers nothing at its
/// asked-for size is kept as the absence it is, so a mark a bar draws on every
/// event is not sampled again to answer the same nothing.
#[derive(Default)]
pub(super) struct MarkRasterCache {
    entries: HashMap<MarkRasterKey, Option<Rc<MarkRaster>>>,
    bytes: usize,
}

/// Caps cached mark rasters and clears the whole cache on overflow to prevent unbounded growth
/// across display-scale changes; active marks re-sample in the same composition.
const MAX_CACHED_MARK_RASTERS: usize = 512;
const MAX_CACHED_MARK_RASTER_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static MARK_RASTERS: RefCell<MarkRasterCache> = RefCell::new(MarkRasterCache::default());
}

/// One mark as one image, or nothing when the silhouette covers no pixel at
/// this size or weighs more than an image may.
pub(super) fn mark_raster(
    mark: StatusMark,
    half: i32,
    scale_percent: u32,
    rgba: [u8; 4],
) -> Option<Rc<MarkRaster>> {
    let key: MarkRasterKey = (mark, IconStyle::current(), half, scale_percent, rgba);
    if let Some(cached) = MARK_RASTERS.with(|cache| cache.borrow().entries.get(&key).cloned()) {
        return cached;
    }
    let raster = build_mark_raster(mark, half, scale_percent, rgba);
    MARK_RASTERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let bytes = raster
            .as_ref()
            .map_or(0, |raster| raster.image.pixels.len());
        if cache.entries.len() >= MAX_CACHED_MARK_RASTERS
            || cache.bytes.saturating_add(bytes) > MAX_CACHED_MARK_RASTER_BYTES
        {
            cache.entries.clear();
            cache.bytes = 0;
        }
        cache.bytes = cache.bytes.saturating_add(bytes);
        cache.entries.insert(key, raster.clone());
    });
    raster
}

fn build_mark_raster(
    mark: StatusMark,
    half: i32,
    scale_percent: u32,
    rgba: [u8; 4],
) -> Option<Rc<MarkRaster>> {
    let runs = status_mark_runs(mark, half, scale_percent);
    // Sampler runs are disjoint maximal rectangles, so pixels can be filled directly without
    // blending.
    let (left, top, right, bottom) = runs.iter().fold(
        (i32::MAX, i32::MAX, i32::MIN, i32::MIN),
        |(left, top, right, bottom), run| {
            (
                left.min(run.x),
                top.min(run.y),
                right.max(run.x + run.width),
                bottom.max(run.y + run.height),
            )
        },
    );
    let width = right.checked_sub(left).filter(|width| *width > 0)?;
    let height = bottom.checked_sub(top).filter(|height| *height > 0)?;
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if width > i32::try_from(MAX_RASTER_IMAGE_EXTENT).expect("raster extent fits i32")
        || height > i32::try_from(MAX_RASTER_IMAGE_EXTENT).expect("raster extent fits i32")
        || pixel_count > MAX_RASTER_IMAGE_PIXELS
    {
        return None;
    }
    let stride = usize::try_from(width).expect("positive raster width fits usize");
    let mut pixels = vec![0_u8; pixel_count.checked_mul(4)?];
    for run in runs.iter() {
        let sample = premultiplied_rgba(rgba, run.sample);
        for row in run.y..run.y + run.height {
            let row = usize::try_from(row - top).expect("a run stays inside the sampled box");
            for column in run.x..run.x + run.width {
                let column =
                    usize::try_from(column - left).expect("a run stays inside the sampled box");
                let offset = (row * stride + column) * 4;
                pixels[offset..offset + 4].copy_from_slice(&sample);
            }
        }
    }
    let width = u32::try_from(width).expect("bounded raster width fits u32");
    let height = u32::try_from(height).expect("bounded raster height fits u32");
    let id = raster_image_identity(width, height, &pixels);
    Some(Rc::new(MarkRaster {
        left,
        top,
        image: Arc::new(RasterImage {
            id,
            width,
            height,
            pixels: Arc::from(pixels),
        }),
    }))
}
