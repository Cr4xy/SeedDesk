//! Shared shelf-packing RGBA8 atlas: packs glyphs and vello_cpu bitmaps into 2048x2048 pages under
//! a 96 MiB LRU cap, while registered ResourceId images get pinned pages under a separate 256 MiB
//! raster budget never touched by eviction.
//! Keeps a CPU backing store for Tier 0 and a dirty sub-rectangle queue (take_dirty_uploads) so
//! Tier 1 and Tier 2 only upload changed regions.

use std::collections::{HashMap, HashSet};

use anyhow::{bail, ensure};
use seeddesk_scene::{
    FillRule, ResourceId, StrokeCap, StrokeJoin, VectorFill, VectorPathCommand, VectorStroke,
};
use serde::{Deserialize, Serialize};

/// Cache key for one rasterized glyph bitmap in TextureAtlas; size_tenths is logical font size and
/// scale_percent is rasterization scale.
/// A 200 % entry holds a 2x pixel bitmap drawn at the same logical size (place_glyph) so the output
/// camera maps it 1:1 onto physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GlyphKey {
    pub font_id: u32,
    pub glyph_id: u32,
    pub size_tenths: u16,
    pub subpixel_bin: u8,
    pub scale_percent: u16,
}

impl GlyphKey {
    /// The key of glyph `glyph_id` of `font_id` at logical `font_size_px`
    /// with its pen at logical x `pen_x`, rasterized for `scale_percent`:
    /// the subpixel bin is that of the pen's physical position.
    #[must_use]
    pub fn at_scale(
        font_id: u32,
        glyph_id: u32,
        font_size_px: f32,
        pen_x: f32,
        scale_percent: u16,
    ) -> Self {
        let scale_percent = scale_percent.max(1);
        let scale = f32::from(scale_percent) / 100.0;
        let size_tenths = (font_size_px * 10.0)
            .round()
            .clamp(0.0, f32::from(u16::MAX)) as u16;
        let subpixel_bin = (((pen_x * scale).rem_euclid(1.0) * 4.0).floor() as u8).min(3);
        Self {
            font_id,
            glyph_id,
            size_tenths,
            subpixel_bin,
            scale_percent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VectorCacheKey {
    pub path_hash: u64,
    pub width: u16,
    pub height: u16,
    pub scale_percent: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AtlasRegion {
    pub page: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GlyphEntry {
    pub region: AtlasRegion,
    pub bearing_x: i32,
    pub bearing_y: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyUpload {
    pub page: usize,
    pub page_generation: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct Shelf {
    y: u32,
    height: u32,
    cursor_x: u32,
}

#[derive(Clone, Debug)]
struct AtlasPage {
    width: u32,
    height: u32,
    dedicated: bool,
    /// Pinned image page: exempt from LRU eviction and counted against raster_bytes.
    pinned: bool,
    generation: u64,
    last_used_tick: u64,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
    pixels: Vec<u8>,
}

impl AtlasPage {
    fn new(width: u32, height: u32, dedicated: bool, generation: u64, tick: u64) -> Self {
        let bytes = width as usize * height as usize * 4;
        Self {
            width,
            height,
            dedicated,
            pinned: false,
            generation,
            last_used_tick: tick,
            shelves: Vec::new(),
            next_shelf_y: 0,
            pixels: vec![0u8; bytes],
        }
    }

    fn byte_size(&self) -> usize {
        self.pixels.len()
    }

    fn try_allocate(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        if self.dedicated || width > self.width || height > self.height {
            return None;
        }
        // Best-fit existing shelf with vertical slack within 2x to limit waste.
        let mut best_shelf: Option<(usize, u32)> = None;
        for (idx, shelf) in self.shelves.iter().enumerate() {
            if height <= shelf.height
                && shelf.height <= height.saturating_mul(2).max(16)
                && shelf.cursor_x.saturating_add(width) <= self.width
            {
                let slack = shelf.height - height;
                if best_shelf.is_none_or(|(_, best_slack)| slack < best_slack) {
                    best_shelf = Some((idx, slack));
                }
            }
        }
        if let Some((idx, _)) = best_shelf {
            let shelf = &mut self.shelves[idx];
            let x = shelf.cursor_x;
            let y = shelf.y;
            shelf.cursor_x += width;
            return Some((x, y));
        }

        if self.next_shelf_y.saturating_add(height) <= self.height {
            let y = self.next_shelf_y;
            self.next_shelf_y += height;
            self.shelves.push(Shelf {
                y,
                height,
                cursor_x: width,
            });
            return Some((0, y));
        }

        None
    }

    fn reset(&mut self, width: u32, height: u32, dedicated: bool, generation: u64, tick: u64) {
        let bytes = width as usize * height as usize * 4;
        if self.pixels.len() == bytes {
            self.pixels.fill(0);
        } else {
            self.pixels = vec![0u8; bytes];
        }
        self.width = width;
        self.height = height;
        self.dedicated = dedicated;
        self.pinned = false;
        self.generation = generation;
        self.last_used_tick = tick;
        self.shelves.clear();
        self.next_shelf_y = 0;
    }

    fn write_rect(&mut self, x: u32, y: u32, width: u32, height: u32, rgba: &[u8]) {
        let dst_stride = self.width as usize * 4;
        let src_stride = width as usize * 4;
        for row in 0..height as usize {
            let dst_offset = (y as usize + row) * dst_stride + x as usize * 4;
            let src_offset = row * src_stride;
            self.pixels[dst_offset..dst_offset + src_stride]
                .copy_from_slice(&rgba[src_offset..src_offset + src_stride]);
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextureAtlas {
    page_size: u32,
    /// The LRU cap on glyph and vector pages.
    max_bytes: usize,
    /// Bytes of the glyph and vector pages, held to `max_bytes`.
    total_bytes: usize,
    /// The budget for registered images' pinned pages.
    max_raster_bytes: usize,
    /// Bytes of registered images' pinned pages, held to `max_raster_bytes`.
    raster_bytes: usize,
    tick: u64,
    /// The tick the frame being drawn began at, once frames are drawn: a page
    /// used after it holds something the frame draws, so it is no victim.
    frame_start: Option<u64>,
    /// The tick the frame before it began at: what that frame used is what a
    /// steady scene draws again, which trimming back to the cap keeps.
    previous_frame_start: Option<u64>,
    next_generation: u64,
    pages: Vec<AtlasPage>,
    glyphs: HashMap<GlyphKey, GlyphEntry>,
    vectors: HashMap<VectorCacheKey, AtlasRegion>,
    images: HashMap<ResourceId, AtlasRegion>,
    premultiplied_images: HashSet<ResourceId>,
    dirty_uploads: Vec<DirtyUpload>,
    evictions: u64,
    /// Glyphs a scene asked [`Self::place_glyph`] for that no bitmap stood
    /// for: each one is a glyph some tier could not draw.
    missing_glyphs: u64,
    /// True when the latest pre-draw background glyph pass hit its per-frame
    /// rasterization cap after making progress, so the renderer must draw one
    /// follow-up frame instead of reusing an incomplete cached image.
    background_glyphs_deferred: bool,
}

impl Default for TextureAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl TextureAtlas {
    pub const DEFAULT_PAGE_SIZE: u32 = 2048;

    pub const DEFAULT_MAX_BYTES: usize = 96 * 1024 * 1024;

    /// Default budget for registered images' pinned pages (`256 MiB`),
    /// apart from [`Self::DEFAULT_MAX_BYTES`]: room for a wallpaper on each
    /// of several 4K outputs beside the desktop's icons.
    pub const DEFAULT_MAX_RASTER_BYTES: usize = 256 * 1024 * 1024;

    /// Creates an empty atlas (2048x2048 pages, 96 MiB LRU cap); pages are allocated lazily on
    /// first insertion.
    pub fn new() -> Self {
        Self::with_config(Self::DEFAULT_PAGE_SIZE, Self::DEFAULT_MAX_BYTES)
    }

    pub fn with_config(page_size: u32, max_bytes: usize) -> Self {
        Self::with_budgets(page_size, max_bytes, Self::DEFAULT_MAX_RASTER_BYTES)
    }

    pub fn with_budgets(page_size: u32, max_bytes: usize, max_raster_bytes: usize) -> Self {
        let page_size = page_size.max(1);
        let min_page_bytes = page_size as usize * page_size as usize * 4;
        Self {
            page_size,
            max_bytes: max_bytes.max(min_page_bytes),
            total_bytes: 0,
            max_raster_bytes,
            raster_bytes: 0,
            tick: 1,
            frame_start: None,
            previous_frame_start: None,
            next_generation: 1,
            pages: Vec::new(),
            glyphs: HashMap::new(),
            vectors: HashMap::new(),
            images: HashMap::new(),
            premultiplied_images: HashSet::new(),
            dirty_uploads: Vec::new(),
            evictions: 0,
            missing_glyphs: 0,
            background_glyphs_deferred: false,
        }
    }

    pub(crate) fn set_background_glyphs_deferred(&mut self, deferred: bool) {
        self.background_glyphs_deferred = deferred;
    }

    pub(crate) fn take_background_glyphs_deferred(&mut self) -> bool {
        std::mem::replace(&mut self.background_glyphs_deferred, false)
    }

    pub fn page_size(&self) -> u32 {
        self.page_size
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn max_raster_bytes(&self) -> usize {
        self.max_raster_bytes
    }

    /// Current CPU backing bytes allocated across all live pages, pinned
    /// image pages included.
    pub fn used_bytes(&self) -> usize {
        self.total_bytes + self.raster_bytes
    }

    pub fn raster_bytes(&self) -> usize {
        self.raster_bytes
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    /// How many glyph placements found no bitmap since the atlas was made:
    /// text a scene asked for and no tier could draw. A scene whose text
    /// draws counts none, so a test can tell a missing glyph from one drawn.
    pub fn missing_glyphs(&self) -> u64 {
        self.missing_glyphs
    }

    pub fn page_dimensions(&self, page: usize) -> Option<(u32, u32)> {
        self.pages.get(page).map(|p| (p.width, p.height))
    }

    /// Generation counter of `page` (increments whenever `page` is evicted/reset).
    pub fn page_generation(&self, page: usize) -> Option<u64> {
        self.pages.get(page).map(|p| p.generation)
    }

    /// CPU RGBA8 backing slice and dimensions of `page`, for Tier 0 sampling.
    pub fn page_pixels(&self, page: usize) -> Option<(&[u8], u32, u32)> {
        self.pages
            .get(page)
            .map(|p| (p.pixels.as_slice(), p.width, p.height))
    }

    /// Reads one RGBA8 texel from `page` at `(x, y)`, clamping to page bounds.
    #[inline]
    pub fn sample_texel(&self, page: usize, x: u32, y: u32) -> [u8; 4] {
        let Some(p) = self.pages.get(page) else {
            return [0u8; 4];
        };
        if p.width == 0 || p.height == 0 {
            return [0u8; 4];
        }
        let cx = x.min(p.width - 1) as usize;
        let cy = y.min(p.height - 1) as usize;
        let idx = (cy * p.width as usize + cx) * 4;
        [
            p.pixels[idx],
            p.pixels[idx + 1],
            p.pixels[idx + 2],
            p.pixels[idx + 3],
        ]
    }

    /// Drains all pending dirty sub-rectangle uploads for Tier 2 / Tier 1 GPU sync.
    pub fn take_dirty_uploads(&mut self) -> Vec<DirtyUpload> {
        std::mem::take(&mut self.dirty_uploads)
    }

    pub fn pending_dirty_upload_count(&self) -> usize {
        self.dirty_uploads.len()
    }

    pub fn insert_glyph(
        &mut self,
        key: GlyphKey,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        self.insert_glyph_with_bearing(key, width, height, 0, 0, rgba)
    }

    pub fn insert_glyph_with_bearing(
        &mut self,
        key: GlyphKey,
        width: u32,
        height: u32,
        bearing_x: i32,
        bearing_y: i32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        let region = self.allocate_and_write(width, height, rgba)?;
        self.glyphs.insert(
            key,
            GlyphEntry {
                region,
                bearing_x,
                bearing_y,
            },
        );
        Ok(region)
    }

    /// Looks up a glyph entry, touching its page's LRU timestamp.
    /// Falls back to `subpixel_bin == 0` when an exact subpixel bin is absent.
    pub fn get_glyph(&mut self, key: GlyphKey) -> Option<GlyphEntry> {
        let entry = self.glyphs.get(&key).copied().or_else(|| {
            if key.subpixel_bin != 0 {
                self.glyphs
                    .get(&GlyphKey {
                        subpixel_bin: 0,
                        ..key
                    })
                    .copied()
            } else {
                None
            }
        })?;
        self.touch_page(entry.region.page);
        Some(entry)
    }

    /// Returns the glyph entry and logical coverage rect at logical pen on an output at
    /// scale_percent, mapping scaled bitmaps 1:1 onto physical pixels.
    /// Falls back to the 100 % bitmap at its own pixel size (stretched by the camera); at 100 %
    /// both use pixel size at pen.floor() + bearing.
    pub fn place_glyph(
        &mut self,
        font_id: u32,
        glyph_id: u32,
        font_size_px: f32,
        pen: [f32; 2],
        scale_percent: u16,
    ) -> Option<(GlyphEntry, seeddesk_scene::RectF)> {
        let scaled = GlyphKey::at_scale(font_id, glyph_id, font_size_px, pen[0], scale_percent);
        let found = match self.get_glyph(scaled) {
            Some(entry) => Some((entry, f32::from(scaled.scale_percent) / 100.0)),
            None if scaled.scale_percent != 100 => self
                .get_glyph(GlyphKey::at_scale(
                    font_id,
                    glyph_id,
                    font_size_px,
                    pen[0],
                    100,
                ))
                .map(|entry| (entry, 1.0)),
            None => None,
        };
        let Some((entry, scale)) = found else {
            self.missing_glyphs = self.missing_glyphs.saturating_add(1);
            return None;
        };
        let rect = seeddesk_scene::RectF::new(
            ((pen[0] * scale).floor() + entry.bearing_x as f32) / scale,
            ((pen[1] * scale).floor() + entry.bearing_y as f32) / scale,
            entry.region.width as f32 / scale,
            entry.region.height as f32 / scale,
        );
        Some((entry, rect))
    }

    pub fn peek_glyph(&self, key: GlyphKey) -> Option<GlyphEntry> {
        self.glyphs.get(&key).copied()
    }

    /// Registers or replaces a straight-alpha RGBA8 image under ResourceId on its own pinned page
    /// exempt from glyph/vector LRU eviction.
    /// Fails atomically (leaving id unregistered) if it exceeds the raster budget alongside
    /// existing registered images.
    pub fn insert_image(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        self.insert_image_with_alpha(id, width, height, rgba, false)
    }

    /// Registers or replaces a premultiplied RGBA8 image (R, G, B <= A) under ResourceId.
    /// Every tier samples it as premultiplied so it composites with exact premultiplied source-over
    /// without multiplying by alpha twice.
    pub fn insert_image_premultiplied(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        self.insert_image_with_alpha(id, width, height, rgba, true)
    }

    fn insert_image_with_alpha(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: &[u8],
        premultiplied: bool,
    ) -> anyhow::Result<AtlasRegion> {
        // A replaced image's page is freed before its successor is placed,
        // so a replacement needs no more budget than the larger of the two.
        self.remove_image(id);
        let region = self.allocate_pinned(width, height, rgba)?;
        self.images.insert(id, region);
        if premultiplied {
            self.premultiplied_images.insert(id);
        }
        Ok(region)
    }

    pub fn image_is_premultiplied(&self, id: ResourceId) -> bool {
        self.premultiplied_images.contains(&id)
    }

    /// Removes image `id`, returning whether it was registered, and frees
    /// its pinned page's memory at once.
    pub fn remove_image(&mut self, id: ResourceId) -> bool {
        self.premultiplied_images.remove(&id);
        let Some(region) = self.images.remove(&id) else {
            return false;
        };
        let page = region.page;
        if self.pages.get(page).is_some_and(|p| p.pinned) {
            let tick = self.next_tick();
            let gen = self.next_generation;
            self.next_generation = self.next_generation.saturating_add(1);
            let bytes = self.pages[page].byte_size();
            self.pages[page].reset(0, 0, true, gen, tick);
            self.raster_bytes = self.raster_bytes.saturating_sub(bytes);
            self.dirty_uploads.retain(|upload| upload.page != page);
        }
        true
    }

    /// Places a registered image on a pinned page of its own, within the
    /// raster budget, reusing a free page slot before the page list grows.
    fn allocate_pinned(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        let bytes = checked_rgba_len(width, height, rgba)?;
        ensure!(
            self.raster_bytes.saturating_add(bytes) <= self.max_raster_bytes,
            "a {width}x{height} raster image ({bytes} bytes) does not fit the raster image \
             budget ({} of {} bytes in use)",
            self.raster_bytes,
            self.max_raster_bytes
        );
        let tick = self.next_tick();
        let gen = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let page_idx = match self.free_page_slot() {
            Some(slot) => {
                self.pages[slot].reset(width, height, true, gen, tick);
                slot
            }
            None => {
                self.pages
                    .push(AtlasPage::new(width, height, true, gen, tick));
                self.pages.len() - 1
            }
        };
        let page = &mut self.pages[page_idx];
        page.pinned = true;
        page.write_rect(0, 0, width, height, rgba);
        self.raster_bytes += bytes;
        self.dirty_uploads.push(DirtyUpload {
            page: page_idx,
            page_generation: gen,
            x: 0,
            y: 0,
            width,
            height,
            rgba: rgba.to_vec(),
        });
        Ok(AtlasRegion {
            page: page_idx,
            x: 0,
            y: 0,
            width,
            height,
        })
    }

    /// The first page slot holding no memory (freed by [`Self::remove_image`]
    /// or an oversized eviction), for reuse before the page list grows.
    /// Begins a frame: from here until the next one, nothing the frame
    /// placed is evicted for something it places later, as a GPU tier draws
    /// the frame's tiles only once all are placed. A frame needing more than
    /// the cap may hold up to [`Self::frame_ceiling`] while it lasts. The next
    /// one first gives back what the cap does not allow of what the last frame
    /// did not use: a scene whose every frame needs more than the cap keeps
    /// what it draws instead of rasterising it again each frame.
    pub fn begin_frame(&mut self) {
        self.previous_frame_start = self.frame_start;
        self.frame_start = Some(self.tick);
        while self.total_bytes > self.max_bytes {
            let stale = self
                .pages
                .iter()
                .enumerate()
                .filter(|(_, page)| {
                    !page.pinned
                        && page.byte_size() > 0
                        && self
                            .previous_frame_start
                            .is_none_or(|start| page.last_used_tick <= start)
                })
                .min_by_key(|(_, page)| page.last_used_tick)
                .map(|(index, _)| index);
            let Some(victim) = stale else {
                break;
            };
            self.release_page(victim);
        }
    }

    /// The most one frame may hold of glyph and vector pages: twice the cap,
    /// so a frame drawing more than the cap allows draws whole instead of
    /// drawing one path with another's pixels.
    fn frame_ceiling(&self) -> usize {
        self.max_bytes.saturating_mul(2)
    }

    /// Whether `page` may be evicted: neither pinned, empty, nor holding
    /// something the frame being drawn uses.
    fn evictable(&self, page: &AtlasPage) -> bool {
        !page.pinned
            && page.byte_size() > 0
            && self
                .frame_start
                .is_none_or(|start| page.last_used_tick <= start)
    }

    /// Evicts `page` and frees its memory, leaving its slot for reuse.
    fn release_page(&mut self, page: usize) {
        self.evict_page_entries(page);
        let old_bytes = self.pages[page].byte_size();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let tick = self.tick;
        self.pages[page].reset(0, 0, true, generation, tick);
        self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
        self.evictions = self.evictions.saturating_add(1);
    }

    fn free_page_slot(&self) -> Option<usize> {
        self.pages.iter().position(|p| p.byte_size() == 0)
    }

    pub fn get_image(&mut self, id: ResourceId) -> Option<AtlasRegion> {
        let region = *self.images.get(&id)?;
        self.touch_page(region.page);
        Some(region)
    }

    pub fn peek_image(&self, id: ResourceId) -> Option<AtlasRegion> {
        self.images.get(&id).copied()
    }

    pub fn insert_vector(
        &mut self,
        key: VectorCacheKey,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        let region = self.allocate_and_write(width, height, rgba)?;
        self.vectors.insert(key, region);
        Ok(region)
    }

    pub fn get_vector(&mut self, key: VectorCacheKey) -> Option<AtlasRegion> {
        let region = *self.vectors.get(&key)?;
        self.touch_page(region.page);
        Some(region)
    }

    pub fn peek_vector(&self, key: VectorCacheKey) -> Option<AtlasRegion> {
        self.vectors.get(&key).copied()
    }

    /// Rasterizes a `VectorPath` through `vello_cpu` on cache miss and stores its
    /// premultiplied RGBA8 bitmap in the atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_rasterize_vector(
        &mut self,
        key: VectorCacheKey,
        origin_offset: [f32; 2],
        commands: &[VectorPathCommand],
        fill: Option<VectorFill>,
        stroke: Option<VectorStroke>,
        fill_rule: FillRule,
    ) -> anyhow::Result<AtlasRegion> {
        if let Some(region) = self.get_vector(key) {
            return Ok(region);
        }
        let width = key.width.max(1);
        let height = key.height.max(1);
        let pixels = rasterize_vector_bitmap(
            width,
            height,
            origin_offset,
            commands,
            fill,
            stroke,
            fill_rule,
        );
        self.insert_vector(key, u32::from(width), u32::from(height), &pixels)
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn touch_page(&mut self, page: usize) {
        let tick = self.next_tick();
        if let Some(p) = self.pages.get_mut(page) {
            p.last_used_tick = tick;
        }
    }

    fn allocate_and_write(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> anyhow::Result<AtlasRegion> {
        let expected_bytes = checked_rgba_len(width, height, rgba)?;

        let tick = self.next_tick();
        let needs_dedicated = width > self.page_size || height > self.page_size;

        if !needs_dedicated {
            for (page_idx, page) in self.pages.iter_mut().enumerate() {
                if let Some((x, y)) = page.try_allocate(width, height) {
                    page.last_used_tick = tick;
                    page.write_rect(x, y, width, height, rgba);
                    let page_generation = page.generation;
                    self.dirty_uploads.push(DirtyUpload {
                        page: page_idx,
                        page_generation,
                        x,
                        y,
                        width,
                        height,
                        rgba: rgba.to_vec(),
                    });
                    return Ok(AtlasRegion {
                        page: page_idx,
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }

            let page_bytes = self.page_size as usize * self.page_size as usize * 4;
            let room = self.total_bytes.saturating_add(page_bytes) <= self.max_bytes;
            // Where every page holds something this frame draws, the frame
            // grows the atlas past its cap, up to its ceiling.
            let victim = if room { None } else { self.select_lru_page() };
            if room
                || (victim.is_none()
                    && self.total_bytes.saturating_add(page_bytes) <= self.frame_ceiling())
            {
                let gen = self.next_generation;
                self.next_generation = self.next_generation.saturating_add(1);
                let mut page = AtlasPage::new(self.page_size, self.page_size, false, gen, tick);
                let (x, y) = page
                    .try_allocate(width, height)
                    .ok_or_else(|| anyhow::anyhow!("item does not fit on fresh atlas page"))?;
                page.write_rect(x, y, width, height, rgba);
                self.total_bytes += page.byte_size();
                let page_idx = match self.free_page_slot() {
                    Some(slot) => {
                        self.pages[slot] = page;
                        slot
                    }
                    None => {
                        self.pages.push(page);
                        self.pages.len() - 1
                    }
                };
                self.dirty_uploads.push(DirtyUpload {
                    page: page_idx,
                    page_generation: gen,
                    x,
                    y,
                    width,
                    height,
                    rgba: rgba.to_vec(),
                });
                return Ok(AtlasRegion {
                    page: page_idx,
                    x,
                    y,
                    width,
                    height,
                });
            }

            let victim = victim.ok_or_else(|| {
                anyhow::anyhow!("the frame needs more atlas pages than it may hold")
            })?;
            self.evict_page_entries(victim);
            let old_bytes = self.pages[victim].byte_size();
            let new_bytes = page_bytes;
            // A frame may hold up to its ceiling; later frames trim back to
            // the cap.
            if self
                .total_bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes)
                > self.frame_ceiling()
            {
                bail!("atlas memory cap cannot accommodate a new shelf page");
            }
            let gen = self.next_generation;
            self.next_generation = self.next_generation.saturating_add(1);
            self.pages[victim].reset(self.page_size, self.page_size, false, gen, tick);
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes) + new_bytes;
            let (x, y) = self.pages[victim]
                .try_allocate(width, height)
                .ok_or_else(|| anyhow::anyhow!("item does not fit after page eviction"))?;
            self.pages[victim].write_rect(x, y, width, height, rgba);
            self.evictions = self.evictions.saturating_add(1);
            self.dirty_uploads.push(DirtyUpload {
                page: victim,
                page_generation: gen,
                x,
                y,
                width,
                height,
                rgba: rgba.to_vec(),
            });
            return Ok(AtlasRegion {
                page: victim,
                x,
                y,
                width,
                height,
            });
        }

        ensure!(
            expected_bytes <= self.max_bytes,
            "oversized atlas image ({expected_bytes} bytes) exceeds atlas cap ({} bytes)",
            self.max_bytes
        );
        let mut reuse_slot: Option<usize> = self.free_page_slot();
        while self.total_bytes.saturating_add(expected_bytes) > self.max_bytes {
            let Some(victim) = self.select_lru_page() else {
                // Everything left is drawn by this frame: it may grow the
                // atlas up to its ceiling.
                if self.total_bytes.saturating_add(expected_bytes) <= self.frame_ceiling() {
                    break;
                }
                bail!("cannot free sufficient atlas memory for oversized image");
            };
            self.evict_page_entries(victim);
            let old_bytes = self.pages[victim].byte_size();
            let gen = self.next_generation;
            self.next_generation = self.next_generation.saturating_add(1);
            self.pages[victim].reset(0, 0, true, gen, tick);
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            self.evictions = self.evictions.saturating_add(1);
            reuse_slot = Some(victim);
        }

        let gen = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let page_idx = if let Some(slot) = reuse_slot {
            self.pages[slot].reset(width, height, true, gen, tick);
            self.pages[slot].write_rect(0, 0, width, height, rgba);
            self.total_bytes += expected_bytes;
            slot
        } else {
            let mut page = AtlasPage::new(width, height, true, gen, tick);
            page.write_rect(0, 0, width, height, rgba);
            let idx = self.pages.len();
            self.total_bytes += page.byte_size();
            self.pages.push(page);
            idx
        };
        self.dirty_uploads.push(DirtyUpload {
            page: page_idx,
            page_generation: gen,
            x: 0,
            y: 0,
            width,
            height,
            rgba: rgba.to_vec(),
        });
        Ok(AtlasRegion {
            page: page_idx,
            x: 0,
            y: 0,
            width,
            height,
        })
    }

    /// The least recently used glyph or vector page; a registered image's
    /// pinned page, and a page the frame being drawn uses, is never a victim.
    fn select_lru_page(&self) -> Option<usize> {
        self.pages
            .iter()
            .enumerate()
            .filter(|(_, p)| self.evictable(p))
            .min_by_key(|(_, p)| p.last_used_tick)
            .map(|(idx, _)| idx)
    }

    fn evict_page_entries(&mut self, page: usize) {
        self.glyphs.retain(|_, entry| entry.region.page != page);
        self.vectors.retain(|_, region| region.page != page);
        self.images.retain(|_, region| region.page != page);
        let images = &self.images;
        self.premultiplied_images
            .retain(|id| images.contains_key(id));
        self.dirty_uploads.retain(|upload| upload.page != page);
    }
}

fn checked_rgba_len(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<usize> {
    ensure!(
        width > 0 && height > 0,
        "atlas allocation dimensions must be positive"
    );
    let expected_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("atlas allocation byte size overflow"))?;
    ensure!(
        rgba.len() == expected_bytes,
        "atlas pixel buffer length {} does not match {}x{}x4 ({expected_bytes})",
        rgba.len(),
        width,
        height
    );
    Ok(expected_bytes)
}

pub fn compute_vector_cache_key(
    commands: &[VectorPathCommand],
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    fill_rule: FillRule,
    width: u16,
    height: u16,
    scale_percent: u16,
) -> VectorCacheKey {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mix_f32 = |h: &mut u64, v: f32| {
        let canon = if v == 0.0 { 0.0f32 } else { v };
        mix(h, &canon.to_bits().to_le_bytes());
    };
    let mix_color = |h: &mut u64, c: [f32; 4]| {
        for ch in c {
            mix_f32(h, ch);
        }
    };

    mix(&mut hash, &(commands.len() as u64).to_le_bytes());
    for &cmd in commands {
        match cmd {
            VectorPathCommand::MoveTo { x, y } => {
                mix(&mut hash, &[0]);
                mix_f32(&mut hash, x);
                mix_f32(&mut hash, y);
            }
            VectorPathCommand::LineTo { x, y } => {
                mix(&mut hash, &[1]);
                mix_f32(&mut hash, x);
                mix_f32(&mut hash, y);
            }
            VectorPathCommand::QuadTo { x1, y1, x, y } => {
                mix(&mut hash, &[2]);
                mix_f32(&mut hash, x1);
                mix_f32(&mut hash, y1);
                mix_f32(&mut hash, x);
                mix_f32(&mut hash, y);
            }
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                mix(&mut hash, &[3]);
                mix_f32(&mut hash, x1);
                mix_f32(&mut hash, y1);
                mix_f32(&mut hash, x2);
                mix_f32(&mut hash, y2);
                mix_f32(&mut hash, x);
                mix_f32(&mut hash, y);
            }
            VectorPathCommand::Close => mix(&mut hash, &[4]),
        }
    }
    match fill {
        None => mix(&mut hash, &[0]),
        Some(VectorFill::Solid(c)) => {
            mix(&mut hash, &[1]);
            mix_color(&mut hash, c.0);
        }
        Some(VectorFill::LinearGradient {
            start,
            end,
            from,
            to,
        }) => {
            mix(&mut hash, &[2]);
            mix_f32(&mut hash, start[0]);
            mix_f32(&mut hash, start[1]);
            mix_f32(&mut hash, end[0]);
            mix_f32(&mut hash, end[1]);
            mix_color(&mut hash, from.0);
            mix_color(&mut hash, to.0);
        }
        Some(VectorFill::RadialGradient {
            center,
            radius,
            from,
            to,
        }) => {
            mix(&mut hash, &[3]);
            mix_f32(&mut hash, center[0]);
            mix_f32(&mut hash, center[1]);
            mix_f32(&mut hash, radius);
            mix_color(&mut hash, from.0);
            mix_color(&mut hash, to.0);
        }
    }
    match stroke {
        None => mix(&mut hash, &[0]),
        Some(s) => {
            mix(&mut hash, &[1]);
            mix_color(&mut hash, s.color.0);
            mix_f32(&mut hash, s.width);
            mix(&mut hash, &[s.cap as u8, s.join as u8]);
            mix_f32(&mut hash, s.miter_limit);
        }
    }
    mix(&mut hash, &[fill_rule as u8]);

    VectorCacheKey {
        path_hash: hash,
        width,
        height,
        scale_percent,
    }
}

/// Rasterizes a vector path via `crate::vector::bez_path` and `vello_cpu` into
/// premultiplied RGBA8 pixels.
pub fn rasterize_vector_bitmap(
    width: u16,
    height: u16,
    origin_offset: [f32; 2],
    commands: &[VectorPathCommand],
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    fill_rule: FillRule,
) -> Vec<u8> {
    let translated: Vec<VectorPathCommand> = if origin_offset[0] == 0.0 && origin_offset[1] == 0.0 {
        commands.to_vec()
    } else {
        let (ox, oy) = (origin_offset[0], origin_offset[1]);
        commands
            .iter()
            .map(|&cmd| match cmd {
                VectorPathCommand::MoveTo { x, y } => VectorPathCommand::MoveTo {
                    x: x - ox,
                    y: y - oy,
                },
                VectorPathCommand::LineTo { x, y } => VectorPathCommand::LineTo {
                    x: x - ox,
                    y: y - oy,
                },
                VectorPathCommand::QuadTo { x1, y1, x, y } => VectorPathCommand::QuadTo {
                    x1: x1 - ox,
                    y1: y1 - oy,
                    x: x - ox,
                    y: y - oy,
                },
                VectorPathCommand::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => VectorPathCommand::CubicTo {
                    x1: x1 - ox,
                    y1: y1 - oy,
                    x2: x2 - ox,
                    y2: y2 - oy,
                    x: x - ox,
                    y: y - oy,
                },
                VectorPathCommand::Close => VectorPathCommand::Close,
            })
            .collect()
    };

    let path = crate::vector::bez_path(&translated);
    let mut context = vello_cpu::RenderContext::new(width, height);
    context.set_fill_rule(match fill_rule {
        FillRule::NonZero => vello_cpu::peniko::Fill::NonZero,
        FillRule::EvenOdd => vello_cpu::peniko::Fill::EvenOdd,
    });

    if let Some(fill_style) = fill {
        match fill_style {
            VectorFill::Solid(color) => {
                let [r, g, b, a] = color.to_rgba8();
                context.set_paint(vello_cpu::peniko::Color::from_rgba8(r, g, b, a));
            }
            VectorFill::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                let [r0, g0, b0, a0] = from.to_rgba8();
                let [r1, g1, b1, a1] = to.to_rgba8();
                let grad = vello_cpu::peniko::Gradient::new_linear(
                    (
                        f64::from(start[0] - origin_offset[0]),
                        f64::from(start[1] - origin_offset[1]),
                    ),
                    (
                        f64::from(end[0] - origin_offset[0]),
                        f64::from(end[1] - origin_offset[1]),
                    ),
                )
                .with_stops([
                    (
                        0.0_f32,
                        vello_cpu::peniko::Color::from_rgba8(r0, g0, b0, a0),
                    ),
                    (
                        1.0_f32,
                        vello_cpu::peniko::Color::from_rgba8(r1, g1, b1, a1),
                    ),
                ]);
                context.set_paint(grad);
            }
            VectorFill::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                let [r0, g0, b0, a0] = from.to_rgba8();
                let [r1, g1, b1, a1] = to.to_rgba8();
                let grad = vello_cpu::peniko::Gradient::new_radial(
                    (
                        f64::from(center[0] - origin_offset[0]),
                        f64::from(center[1] - origin_offset[1]),
                    ),
                    radius.max(1e-4),
                )
                .with_stops([
                    (
                        0.0_f32,
                        vello_cpu::peniko::Color::from_rgba8(r0, g0, b0, a0),
                    ),
                    (
                        1.0_f32,
                        vello_cpu::peniko::Color::from_rgba8(r1, g1, b1, a1),
                    ),
                ]);
                context.set_paint(grad);
            }
        }
        context.fill_path(&path);
    }

    if let Some(stroke_style) = stroke {
        if stroke_style.width > 0.0 {
            let [r, g, b, a] = stroke_style.color.to_rgba8();
            let cap = match stroke_style.cap {
                StrokeCap::Butt => vello_cpu::kurbo::Cap::Butt,
                StrokeCap::Round => vello_cpu::kurbo::Cap::Round,
                StrokeCap::Square => vello_cpu::kurbo::Cap::Square,
            };
            let join = match stroke_style.join {
                StrokeJoin::Miter => vello_cpu::kurbo::Join::Miter,
                StrokeJoin::Round => vello_cpu::kurbo::Join::Round,
                StrokeJoin::Bevel => vello_cpu::kurbo::Join::Bevel,
            };
            let mut kurbo_stroke = vello_cpu::kurbo::Stroke::new(f64::from(stroke_style.width));
            kurbo_stroke.start_cap = cap;
            kurbo_stroke.end_cap = cap;
            kurbo_stroke.join = join;
            kurbo_stroke.miter_limit = f64::from(stroke_style.miter_limit.max(1.0));
            context.set_stroke(kurbo_stroke);
            context.set_paint(vello_cpu::peniko::Color::from_rgba8(r, g, b, a));
            context.stroke_path(&path);
        }
    }

    context.flush();
    let mut pixmap = vello_cpu::Pixmap::new(width, height);
    context.render(&mut pixmap, &mut vello_cpu::Resources::new());
    let pixels: &[u8] = bytemuck::cast_slice(pixmap.data());
    pixels.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame keeps every tile it placed, growing the atlas past its cap up
    /// to the frame's ceiling; later frames give back what the cap does not
    /// allow of what the frame before them did not use.
    #[test]
    fn a_frame_keeps_what_it_placed_and_the_next_gives_back_the_excess() {
        let page_bytes = 16 * 16 * 4;
        let mut atlas = TextureAtlas::with_config(16, 2 * page_bytes);
        let tile = |shade: u8| [shade, 0, 0, 255].repeat(12 * 12);
        let key = |id: u64| VectorCacheKey {
            path_hash: id,
            width: 12,
            height: 12,
            scale_percent: 100,
        };
        atlas.begin_frame();
        // Each 12 by 12 tile takes a 16 by 16 page of its own.
        let placed: Vec<AtlasRegion> = (0..4u8)
            .map(|id| {
                atlas
                    .insert_vector(key(id.into()), 12, 12, &tile(id))
                    .unwrap()
            })
            .collect();
        assert_eq!(atlas.evictions(), 0, "nothing the frame draws is evicted");
        for (id, region) in placed.iter().enumerate() {
            assert_eq!(atlas.peek_vector(key(id as u64)), Some(*region));
            let page = &atlas.pages[region.page];
            let at = (region.y as usize * page.width as usize + region.x as usize) * 4;
            assert_eq!(page.pixels[at], id as u8, "tile {id} keeps its own pixels");
        }
        assert_eq!(atlas.total_bytes, 4 * page_bytes);
        // The ceiling is twice the cap: a fifth page is refused.
        assert!(atlas.insert_vector(key(9), 12, 12, &tile(9)).is_err());

        // The next frame keeps what the last one drew, as a steady scene
        // draws it again.
        atlas.begin_frame();
        assert_eq!(
            atlas.total_bytes,
            4 * page_bytes,
            "the last frame's tiles stay"
        );
        assert_eq!(atlas.evictions(), 0);
        assert!(atlas.get_vector(key(3)).is_some());
        // What that frame did not draw again goes once another begins, the
        // least recently used first, until the atlas is within its cap.
        atlas.begin_frame();
        assert_eq!(atlas.total_bytes, 2 * page_bytes, "back within the cap");
        assert_eq!(atlas.evictions(), 2);
        assert!(atlas.peek_vector(key(3)).is_some());
        assert!(atlas.peek_vector(key(2)).is_some());
        assert!(atlas.peek_vector(key(0)).is_none());
        assert!(atlas.peek_vector(key(1)).is_none());
        // A later frame evicts what earlier frames placed, as before.
        atlas.begin_frame();
        atlas.insert_vector(key(7), 12, 12, &tile(7)).unwrap();
        assert_eq!(atlas.total_bytes, 2 * page_bytes);
    }

    /// A frame after one that held more than the cap replaces the last
    /// frame's tiles with its own, as an animated scene's paths are new in
    /// every frame.
    #[test]
    fn a_frame_after_one_beyond_the_cap_places_new_tiles_over_the_last() {
        let page_bytes = 16 * 16 * 4;
        let mut atlas = TextureAtlas::with_config(16, 2 * page_bytes);
        let tile = |shade: u8| [shade, 0, 0, 255].repeat(12 * 12);
        let key = |id: u64| VectorCacheKey {
            path_hash: id,
            width: 12,
            height: 12,
            scale_percent: 100,
        };
        for frame in 0..3u64 {
            atlas.begin_frame();
            for id in 0..4 {
                let id = frame * 4 + id;
                let region = atlas
                    .insert_vector(key(id), 12, 12, &tile(id as u8))
                    .unwrap_or_else(|error| panic!("frame {frame}, tile {id}: {error:#}"));
                let page = &atlas.pages[region.page];
                let at = (region.y as usize * page.width as usize + region.x as usize) * 4;
                assert_eq!(page.pixels[at], id as u8);
            }
            assert_eq!(atlas.total_bytes, 4 * page_bytes);
        }
    }

    #[test]
    fn shelf_packing_dirty_uploads_and_lru_eviction_stay_within_cap() {
        let mut atlas = TextureAtlas::with_config(16, 2048);
        let red = [255u8, 0, 0, 255].repeat(8 * 8);
        let green = [0u8, 255, 0, 255].repeat(8 * 8);

        for id in 0..4u32 {
            let key = GlyphKey {
                font_id: 1,
                glyph_id: id,
                size_tenths: 140,
                subpixel_bin: 0,
                scale_percent: 100,
            };
            let region = atlas.insert_glyph(key, 8, 8, &red).unwrap();
            assert_eq!(region.page, 0);
        }
        assert_eq!(atlas.page_count(), 1);
        assert_eq!(atlas.used_bytes(), 1024);

        let dirty = atlas.take_dirty_uploads();
        assert_eq!(dirty.len(), 4);
        assert_eq!(atlas.pending_dirty_upload_count(), 0);

        let vector = |id: u64| VectorCacheKey {
            path_hash: id,
            width: 8,
            height: 8,
            scale_percent: 100,
        };
        for id in 10..14u64 {
            let region = atlas.insert_vector(vector(id), 8, 8, &green).unwrap();
            assert_eq!(region.page, 1);
        }
        assert_eq!(atlas.page_count(), 2);
        assert_eq!(atlas.used_bytes(), 2048);

        assert!(atlas
            .get_glyph(GlyphKey {
                font_id: 1,
                glyph_id: 0,
                size_tenths: 140,
                subpixel_bin: 0,
                scale_percent: 100,
            })
            .is_some());

        let region = atlas.insert_vector(vector(99), 8, 8, &red).unwrap();
        assert_eq!(region.page, 1);
        assert_eq!(atlas.evictions(), 1);
        assert!(atlas.used_bytes() <= 2048);
        assert!(atlas.peek_vector(vector(10)).is_none());
        assert!(atlas
            .peek_glyph(GlyphKey {
                font_id: 1,
                glyph_id: 0,
                size_tenths: 140,
                subpixel_bin: 0,
                scale_percent: 100,
            })
            .is_some());
    }
    #[test]
    fn premultiplied_images_are_tagged_and_removing_a_dedicated_image_frees_its_page() {
        let mut atlas = TextureAtlas::with_config(16, 16 * 16 * 4 * 4);
        let small = [64u8, 0, 0, 128].repeat(4 * 4);
        atlas
            .insert_image_premultiplied(ResourceId(1), 4, 4, &small)
            .unwrap();
        atlas.insert_image(ResourceId(2), 4, 4, &small).unwrap();
        assert!(atlas.image_is_premultiplied(ResourceId(1)));
        assert!(!atlas.image_is_premultiplied(ResourceId(2)));

        atlas.insert_image(ResourceId(1), 4, 4, &small).unwrap();
        assert!(!atlas.image_is_premultiplied(ResourceId(1)));

        let big = [0u8, 0, 0, 255].repeat(20 * 20);
        let region = atlas
            .insert_image_premultiplied(ResourceId(3), 20, 20, &big)
            .unwrap();
        let before = atlas.used_bytes();
        let pages = atlas.page_count();
        assert!(atlas.remove_image(ResourceId(3)));
        assert!(!atlas.remove_image(ResourceId(3)));
        assert!(atlas.peek_image(ResourceId(3)).is_none());
        assert!(!atlas.image_is_premultiplied(ResourceId(3)));
        assert_eq!(atlas.used_bytes(), before - 20 * 20 * 4);
        assert_eq!(atlas.page_dimensions(region.page), Some((0, 0)));
        atlas.insert_image(ResourceId(4), 20, 20, &big).unwrap();
        assert_eq!(atlas.page_count(), pages);
        assert_eq!(atlas.peek_image(ResourceId(4)).unwrap().page, region.page);

        let small_page = atlas.peek_image(ResourceId(2)).unwrap().page;
        assert!(atlas.remove_image(ResourceId(2)));
        assert_eq!(atlas.page_dimensions(small_page), Some((0, 0)));
        assert!(atlas.peek_image(ResourceId(1)).is_some());
    }

    #[test]
    fn glyphs_are_keyed_and_placed_by_output_scale_and_100_percent_is_unchanged() {
        let mut atlas = TextureAtlas::with_config(64, 64 * 64 * 4 * 2);
        let key_100 = GlyphKey::at_scale(3, 9, 12.5, 4.3, 100);
        let key_200 = GlyphKey::at_scale(3, 9, 12.5, 4.3, 200);
        assert_eq!(key_100.size_tenths, key_200.size_tenths);
        assert_ne!(key_100, key_200);
        // The subpixel bin is the pen's: 4.3 at 100 %, 8.6 at 200 %.
        assert_eq!(key_100.subpixel_bin, 1);
        assert_eq!(key_200.subpixel_bin, 2);

        let bitmap = |w: u32, h: u32| vec![255u8; (w * h * 4) as usize];
        atlas
            .insert_glyph_with_bearing(key_100, 6, 10, 1, -8, &bitmap(6, 10))
            .unwrap();
        // At 100 % the bitmap covers its pixel size at the pen's floor plus
        // its bearing, exactly as every tier placed glyphs before scales.
        // Pens in the inserted subpixel bin (1).
        for pen in [[4.3f32, 20.7], [7.25, 0.0], [-3.75, 11.5]] {
            let key = GlyphKey::at_scale(3, 9, 12.5, pen[0], 100);
            let old_bin = ((pen[0].rem_euclid(1.0) * 4.0).floor() as u8).min(3);
            assert_eq!(key.subpixel_bin, old_bin);
            let (entry, rect) = atlas.place_glyph(3, 9, 12.5, pen, 100).unwrap();
            assert_eq!(entry.region.width, 6);
            let old =
                seeddesk_scene::RectF::new(pen[0].floor() + 1.0, pen[1].floor() - 8.0, 6.0, 10.0);
            assert_eq!(rect.x.to_bits(), old.x.to_bits());
            assert_eq!(rect.y.to_bits(), old.y.to_bits());
            assert_eq!(rect.width.to_bits(), old.width.to_bits());
            assert_eq!(rect.height.to_bits(), old.height.to_bits());
        }

        let (fallback, rect) = atlas.place_glyph(3, 9, 12.5, [4.3, 20.7], 200).unwrap();
        assert_eq!(fallback.region.width, 6);
        assert_eq!((rect.width, rect.height), (6.0, 10.0));

        // A 200 % bitmap of twice the pixels covers the same logical size,
        // its physical pen and bearings divided by the scale.
        atlas
            .insert_glyph_with_bearing(key_200, 12, 20, 2, -16, &bitmap(12, 20))
            .unwrap();
        let (entry, rect) = atlas.place_glyph(3, 9, 12.5, [4.3, 20.7], 200).unwrap();
        assert_eq!((entry.region.width, entry.region.height), (12, 20));
        assert_eq!((rect.width, rect.height), (6.0, 10.0));
        assert_eq!(rect.x, (8.0 + 2.0) / 2.0);
        assert_eq!(rect.y, (41.0 - 16.0) / 2.0);
    }

    #[test]
    fn registered_images_are_pinned_through_lru_churn_and_held_to_their_own_budget() {
        let mut atlas = TextureAtlas::with_budgets(16, 2048, 3 * 16 * 16 * 4);
        let wallpaper = [10u8, 20, 30, 255].repeat(16 * 16);
        let icon = [200u8, 0, 0, 255].repeat(16 * 8);
        atlas
            .insert_image(ResourceId(1), 16, 16, &wallpaper)
            .unwrap();
        atlas.insert_image(ResourceId(2), 16, 8, &icon).unwrap();
        let pinned = [
            atlas.peek_image(ResourceId(1)).unwrap(),
            atlas.peek_image(ResourceId(2)).unwrap(),
        ];
        assert_eq!(atlas.raster_bytes(), 16 * 16 * 4 + 16 * 8 * 4);

        // Churn glyphs and vectors through many times the LRU cap, never
        // touching the images, so their pages are the oldest by far.
        let glyph = [0u8, 255, 0, 255].repeat(8 * 8);
        let oversized = [0u8, 0, 255, 255].repeat(20 * 20);
        for round in 0..64u32 {
            let key = GlyphKey {
                font_id: 1,
                glyph_id: round,
                size_tenths: 140,
                subpixel_bin: 0,
                scale_percent: 100,
            };
            atlas.insert_glyph(key, 8, 8, &glyph).unwrap();
            let vector = VectorCacheKey {
                path_hash: u64::from(round),
                width: 8,
                height: 8,
                scale_percent: 100,
            };
            atlas.insert_vector(vector, 8, 8, &glyph).unwrap();
            if round % 8 == 0 {
                let big = VectorCacheKey {
                    path_hash: 1_000 + u64::from(round),
                    width: 20,
                    height: 20,
                    scale_percent: 100,
                };
                atlas.insert_vector(big, 20, 20, &oversized).unwrap();
            }
            assert!(atlas.used_bytes() - atlas.raster_bytes() <= atlas.max_bytes());
        }
        assert!(atlas.evictions() > 16);
        for (id, region) in [ResourceId(1), ResourceId(2)].into_iter().zip(pinned) {
            assert_eq!(atlas.peek_image(id), Some(region));
            let (pixels, width, height) = atlas.page_pixels(region.page).unwrap();
            assert_eq!((width, height), (region.width, region.height));
            let expected = if id == ResourceId(1) {
                &wallpaper
            } else {
                &icon
            };
            assert_eq!(pixels, expected.as_slice());
        }

        let large = [1u8, 2, 3, 255].repeat(32 * 32);
        let refused = atlas.insert_image(ResourceId(3), 32, 32, &large);
        let err = refused.unwrap_err().to_string();
        assert!(err.contains("raster image budget"), "{err}");
        assert!(atlas.peek_image(ResourceId(3)).is_none());
        assert_eq!(atlas.peek_image(ResourceId(1)), Some(pinned[0]));
        assert_eq!(atlas.peek_image(ResourceId(2)), Some(pinned[1]));
        atlas
            .insert_image(ResourceId(1), 16, 16, &wallpaper)
            .unwrap();
        assert!(atlas.remove_image(ResourceId(2)));
        atlas
            .insert_image(ResourceId(3), 16, 16, &wallpaper)
            .unwrap();
        assert_eq!(atlas.raster_bytes(), 2 * 16 * 16 * 4);
    }
}
