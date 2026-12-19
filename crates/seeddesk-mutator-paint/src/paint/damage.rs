//! Two-pass frame damage: planning records device-pixel bounds and signatures without rasterizing,
//! then repainting clips to disagreeing regions from background up to preserve alpha blending. Any
//! resize, stale plan, or pass divergence falls back to a full-window repaint (8M pixels at
//! 1920x1046 @ 200% scale).

use super::{Area, Canvas, Color};

/// A rectangle of the buffer's own device pixels, right and bottom exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl DeviceRect {
    pub const EMPTY: Self = Self {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };

    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        if right <= left || bottom <= top {
            return Self::EMPTY;
        }
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    /// Widened so a full-window rectangle at any supported size cannot
    /// overflow the comparison a merge makes on it.
    fn area(self) -> i64 {
        if self.is_empty() {
            return 0;
        }
        i64::from(self.width()) * i64::from(self.height())
    }

    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub const fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub fn clamped(self, bounds: Self) -> Self {
        Self::new(
            self.left.max(bounds.left),
            self.top.max(bounds.top),
            self.right.min(bounds.right),
            self.bottom.min(bounds.bottom),
        )
    }

    fn covers(self, other: Self) -> bool {
        other.is_empty()
            || (!self.is_empty()
                && self.left <= other.left
                && self.top <= other.top
                && self.right >= other.right
                && self.bottom >= other.bottom)
    }
}

/// Max disjoint damage regions kept separate before merging; avoids turning two small distant
/// updates (e.g., caret and sidebar clock) into one window-sized rect.
pub const MAX_DAMAGE_RECTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Damage {
    rects: [DeviceRect; MAX_DAMAGE_RECTS],
    count: usize,
}

impl Default for Damage {
    fn default() -> Self {
        Self::none()
    }
}

impl Damage {
    pub const fn none() -> Self {
        Self {
            rects: [DeviceRect::EMPTY; MAX_DAMAGE_RECTS],
            count: 0,
        }
    }

    pub fn whole(bounds: DeviceRect) -> Self {
        let mut damage = Self::none();
        damage.add(bounds);
        damage
    }

    pub const fn is_empty(self) -> bool {
        self.count == 0
    }

    pub fn rects(&self) -> &[DeviceRect] {
        &self.rects[..self.count]
    }

    /// Adds a damage region, merging any overlaps because translucent/dimmed draws are
    /// non-idempotent and cannot be painted twice. Once MAX_DAMAGE_RECTS is full, merges with the
    /// region wasting fewest extra pixels.
    pub fn add(&mut self, rect: DeviceRect) {
        if rect.is_empty() {
            return;
        }
        let mut rect = self.absorb_overlapping(rect);
        if self.count == MAX_DAMAGE_RECTS {
            let mut cheapest = 0;
            let mut waste = i64::MAX;
            for (index, existing) in self.rects.iter().enumerate().take(self.count) {
                let cost = existing.union(rect).area() - existing.area();
                if cost < waste {
                    waste = cost;
                    cheapest = index;
                }
            }
            rect = rect.union(self.rects[cheapest]);
            self.remove(cheapest);
            rect = self.absorb_overlapping(rect);
        }
        self.rects[self.count] = rect;
        self.count += 1;
    }

    /// `rect` grown to swallow every region it touches, with those regions
    /// taken out, so what comes back overlaps none of the ones that remain.
    fn absorb_overlapping(&mut self, mut rect: DeviceRect) -> DeviceRect {
        while let Some(index) = self
            .rects()
            .iter()
            .position(|held| held.intersects(rect) || held.covers(rect) || rect.covers(*held))
        {
            rect = rect.union(self.rects[index]);
            self.remove(index);
        }
        rect
    }

    fn remove(&mut self, index: usize) {
        for slot in index..self.count - 1 {
            self.rects[slot] = self.rects[slot + 1];
        }
        self.count -= 1;
        self.rects[self.count] = DeviceRect::EMPTY;
    }

    pub fn merge(&mut self, other: Self) {
        for rect in other.rects() {
            self.add(*rect);
        }
    }

    pub fn intersects(&self, rect: DeviceRect) -> bool {
        self.rects().iter().any(|held| held.intersects(rect))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.rects().iter().any(|held| held.contains(x, y))
    }

    pub fn row_spans(&self, y: i32) -> RowSpans {
        let mut spans = RowSpans::default();
        for rect in self.rects() {
            if y >= rect.top && y < rect.bottom {
                spans.spans[spans.count] = (rect.left, rect.right);
                spans.count += 1;
            }
        }
        spans
    }
}

/// The columns of one row a pass may paint. Copied out of the clip before the
/// pixels are written, because writing them borrows the canvas.
#[derive(Clone, Copy, Debug, Default)]
pub struct RowSpans {
    spans: [(i32, i32); MAX_DAMAGE_RECTS],
    count: usize,
}

impl RowSpans {
    pub fn everything() -> Self {
        Self {
            spans: [(i32::MIN, i32::MAX); MAX_DAMAGE_RECTS],
            count: 1,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.spans[..self.count].iter().copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedDraw {
    pub bounds: DeviceRect,
    pub signature: u64,
}

/// Resync search window past a draw-call mismatch; wide enough for an added control, row, or card,
/// yet bounded so wholesale changes bail out quickly to a full repaint.
pub const MAX_PLAN_RESYNC: usize = 64;

/// Ordered drawing calls for one frame; backing Vec storage is reused across frames because
/// reallocating thousands of entries at 60 Hz defeats partial-repaint savings.
#[derive(Debug, Default)]
pub struct FramePlan {
    draws: Vec<PlannedDraw>,
    /// The buffer size and render scale the calls were planned at. A plan
    /// records device pixels, so one taken at another size describes nothing
    /// about this buffer.
    geometry: Option<FrameGeometry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameGeometry {
    pub width: i32,
    pub height: i32,
    /// The render scale, by its exact bits: two frames drawn at scales that
    /// differ at all place every glyph and edge differently.
    pub scale_bits: u32,
}

impl FrameGeometry {
    pub fn new(width: i32, height: i32, scale: f32) -> Self {
        Self {
            width,
            height,
            scale_bits: scale.to_bits(),
        }
    }
}

impl FramePlan {
    /// Empty the plan and say nothing has been planned yet, which is what
    /// makes the next frame repaint the whole window.
    pub fn forget(&mut self) {
        self.draws.clear();
        self.geometry = None;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn draws(&self) -> &[PlannedDraw] {
        &self.draws
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn geometry(&self) -> Option<FrameGeometry> {
        self.geometry
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn len(&self) -> usize {
        self.draws.len()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    pub fn bounds(&self) -> impl Iterator<Item = DeviceRect> + '_ {
        self.draws.iter().map(|draw| draw.bounds)
    }

    pub fn fingerprint(&self) -> u64 {
        self.draws
            .iter()
            .fold(Signature::of(0), |hash, draw| {
                hash.i32(draw.bounds.left)
                    .i32(draw.bounds.top)
                    .i32(draw.bounds.right)
                    .i32(draw.bounds.bottom)
                    .u64(draw.signature)
            })
            .0
    }

    fn begin(&mut self, geometry: FrameGeometry) {
        self.draws.clear();
        self.geometry = Some(geometry);
    }

    fn push(&mut self, draw: PlannedDraw) {
        self.draws.push(draw);
    }

    fn get(&self, index: usize) -> Option<PlannedDraw> {
        self.draws.get(index).copied()
    }

    /// Computes regions where self and previous disagree, using bounded lookahead resync when call
    /// counts shift. Order-preserving pairing is sound because pixels outside unpaired bounds
    /// receive identical calls, arguments, and order in both frames.
    pub fn damage_since(&self, previous: &Self) -> Option<Damage> {
        let geometry = self.geometry?;
        if previous.geometry != Some(geometry) {
            return None;
        }
        let mut damage = Damage::none();
        let (mut drawn, mut before) = (0, 0);
        'walk: while drawn < self.draws.len() && before < previous.draws.len() {
            if self.draws[drawn] == previous.draws[before] {
                drawn += 1;
                before += 1;
                continue;
            }
            for step in 1..=MAX_PLAN_RESYNC {
                let replaced = self.draws.get(drawn + step).is_some()
                    && self.draws.get(drawn + step) == previous.draws.get(before + step);
                let inserted = self.draws.get(drawn + step) == Some(&previous.draws[before]);
                let removed = previous.draws.get(before + step) == Some(&self.draws[drawn]);
                if !(replaced || inserted || removed) {
                    continue;
                }
                let (drawn_run, before_run) = match (replaced, inserted) {
                    (true, _) => (step, step),
                    (_, true) => (step, 0),
                    _ => (0, step),
                };
                for draw in &self.draws[drawn..drawn + drawn_run] {
                    damage.add(draw.bounds);
                }
                for draw in &previous.draws[before..before + before_run] {
                    damage.add(draw.bounds);
                }
                drawn += drawn_run;
                before += before_run;
                continue 'walk;
            }
            break;
        }
        for draw in self.draws.iter().skip(drawn) {
            damage.add(draw.bounds);
        }
        for draw in previous.draws.iter().skip(before) {
            damage.add(draw.bounds);
        }
        Some(damage)
    }
}

pub enum CanvasWork<'a> {
    /// Paint every pixel: the first frame into a buffer, a window that
    /// changed size, or a frame whose damage could not be established.
    Whole,
    Gpu(&'a mut super::gpu_scene::Scene),
    Planning(&'a mut FramePlan),
    Repainting(Repaint<'a>),
}

pub struct Repaint<'a> {
    damage: Damage,
    plan: &'a FramePlan,
    next: usize,
    /// Set when a repaint call disagrees with its plan entry (e.g., a clock ticked between passes);
    /// invalidates computed damage and triggers a full-window redraw.
    diverged: bool,
}

/// The kind of drawing call a signature belongs to, so two different calls
/// covering the same pixels with the same numbers never look alike.
pub mod call {
    pub const FILL: u8 = 1;
    pub const FILL_RECT: u8 = 2;
    pub const SHADE_RECT: u8 = 3;
    pub const ROUNDED_RECT: u8 = 4;
    pub const TINT_ROUNDED_AREA: u8 = 5;
    pub const BLEND_SHAPE: u8 = 6;
    pub const TEXT: u8 = 7;
    pub const AREA_OPACITY: u8 = 8;
    pub const THUMBNAIL: u8 = 9;
    pub const DIAGONAL: u8 = 10;
    pub const SETTLING_DIM: u8 = 11;
    pub const SHAPED: u8 = 12;
}

/// FNV-1a hash of a call's exact drawing arguments; every pixel-affecting input must be fed here
/// because matching signatures suppress repainting.
#[derive(Clone, Copy, Debug)]
pub struct Signature(u64);

impl Signature {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    pub fn of(call: u8) -> Self {
        Self(Self::OFFSET).byte(call)
    }

    pub fn byte(self, value: u8) -> Self {
        Self((self.0 ^ u64::from(value)).wrapping_mul(Self::PRIME))
    }

    pub fn bytes(self, values: &[u8]) -> Self {
        values.iter().fold(self, |hash, byte| hash.byte(*byte))
    }

    pub fn u64(self, value: u64) -> Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn u32(self, value: u32) -> Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn i32(self, value: i32) -> Self {
        self.u32(value as u32)
    }

    /// Floating point by its exact bits: a shape that moved a thousandth of a
    /// pixel is antialiased differently, and rounding here would hide it.
    pub fn f32(self, value: f32) -> Self {
        self.u32(value.to_bits())
    }

    pub fn f32s(self, values: &[f32]) -> Self {
        values.iter().fold(self, |hash, value| hash.f32(*value))
    }

    pub fn bool(self, value: bool) -> Self {
        self.byte(u8::from(value))
    }

    /// A colour, and whether high contrast moves it, so turning high
    /// contrast on or off repaints everything it changes.
    pub fn color(self, color: Color) -> Self {
        self.byte(color.0)
            .byte(color.1)
            .byte(color.2)
            .bool(seeddesk_ui::appearance::high_contrast())
    }

    pub fn area(self, area: Area) -> Self {
        self.i32(area.x)
            .i32(area.y)
            .i32(area.width)
            .i32(area.height)
    }

    /// Text by its bytes and its length, so no two runs share a signature
    /// because one is a prefix of the other after the fold.
    #[cfg(any(test, feature = "test-support"))]
    pub fn text(self, text: &str) -> Self {
        self.u64(text.len() as u64).bytes(text.as_bytes())
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

impl<'a> Canvas<'a> {
    pub fn over(pixels: &'a mut [u8], device_width: i32, device_height: i32, scale: f32) -> Self {
        Self {
            pixels,
            device_width,
            device_height,
            scale,
            work: CanvasWork::Whole,
            ink: None,
            clip: None,
            origin_y: 0,
            trusted_mask: None,
        }
    }

    pub fn planning(
        device_width: i32,
        device_height: i32,
        scale: f32,
        plan: &'a mut FramePlan,
    ) -> Self {
        plan.begin(FrameGeometry::new(device_width, device_height, scale));
        Self {
            pixels: &mut [],
            device_width,
            device_height,
            scale,
            work: CanvasWork::Planning(plan),
            ink: None,
            clip: None,
            origin_y: 0,
            trusted_mask: None,
        }
    }

    pub fn repainting(
        pixels: &'a mut [u8],
        device_width: i32,
        device_height: i32,
        scale: f32,
        plan: &'a FramePlan,
        damage: Damage,
    ) -> Self {
        Self {
            pixels,
            device_width,
            device_height,
            scale,
            work: CanvasWork::Repainting(Repaint {
                damage,
                plan,
                next: 0,
                diverged: false,
            }),
            ink: None,
            clip: None,
            origin_y: 0,
            trusted_mask: None,
        }
    }

    pub fn bounds(&self) -> DeviceRect {
        let whole = DeviceRect::new(
            0,
            -self.origin_y,
            self.device_width,
            self.device_height - self.origin_y,
        );
        self.clip.map_or(whole, |clip| clip.clamped(whole))
    }

    pub fn diverged(&self) -> bool {
        match &self.work {
            CanvasWork::Repainting(repaint) => repaint.diverged,
            _ => false,
        }
    }

    /// Every pixel-writing call must query skip() first so planning and repainting stay 1:1 with
    /// plan entries; records calls during Planning and culls outside damage during Repainting.
    pub fn skip(&mut self, bounds: DeviceRect, signature: u64) -> bool {
        let bounds = self.output_rect(bounds.clamped(self.bounds()));
        match &mut self.work {
            CanvasWork::Whole => false,
            CanvasWork::Gpu(_) => bounds.is_empty(),
            CanvasWork::Planning(plan) => {
                plan.push(PlannedDraw { bounds, signature });
                true
            }
            CanvasWork::Repainting(repaint) => {
                let planned = repaint.plan.get(repaint.next);
                repaint.next += 1;
                if planned != Some(PlannedDraw { bounds, signature }) {
                    repaint.diverged = true;
                }
                !repaint.damage.intersects(bounds)
            }
        }
    }

    pub fn paints(&self, x: i32, y: i32) -> bool {
        if !self.bounds().contains(x, y) {
            return false;
        }
        match &self.work {
            CanvasWork::Whole | CanvasWork::Gpu(_) => true,
            CanvasWork::Planning(_) => false,
            CanvasWork::Repainting(repaint) => {
                repaint.damage.contains(x, y.saturating_add(self.origin_y))
            }
        }
    }

    pub fn row_spans(&self, y: i32) -> RowSpans {
        let bounds = self.bounds();
        if y < bounds.top || y >= bounds.bottom {
            return RowSpans::default();
        }
        let mut spans = match &self.work {
            CanvasWork::Whole | CanvasWork::Gpu(_) => RowSpans::everything(),
            CanvasWork::Planning(_) => RowSpans::default(),
            CanvasWork::Repainting(repaint) => {
                repaint.damage.row_spans(y.saturating_add(self.origin_y))
            }
        };
        for span in &mut spans.spans[..spans.count] {
            span.0 = span.0.max(bounds.left);
            span.1 = span.1.min(bounds.right);
        }
        spans
    }
}

impl Default for DeviceRect {
    fn default() -> Self {
        Self::EMPTY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> DeviceRect {
        DeviceRect::new(left, top, right, bottom)
    }

    #[test]
    fn a_translated_panel_keeps_raster_planning_and_gpu_inside_its_viewport() {
        let viewport = super::super::Area {
            x: 4,
            y: 20,
            width: 20,
            height: 16,
        };
        for origin in [-40, 40] {
            let paint = |canvas: &mut Canvas<'_>| {
                canvas.clipped(viewport, |canvas| {
                    canvas.translated(origin, |canvas| {
                        super::super::fill_rect(canvas, 0, 16 - origin, 32, 24, Color(240, 10, 20));
                    })
                });
            };
            let mut pixels = vec![0; 32 * 80 * 4];
            paint(&mut Canvas::over(&mut pixels, 32, 80, 1.0));
            for y in 0..80 {
                for x in 0..32 {
                    let pixel = &pixels[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
                    assert_eq!(pixel[3] != 0, (4..24).contains(&x) && (20..36).contains(&y));
                }
            }
            let mut plan = FramePlan::default();
            paint(&mut Canvas::planning(32, 80, 1.0, &mut plan));
            assert!(
                plan.bounds().next().is_some(),
                "the visible paint is planned"
            );
            assert!(plan.bounds().all(|bounds| bounds.left >= 4
                && bounds.right <= 24
                && bounds.top >= 20
                && bounds.bottom <= 36));
            let mut scene = super::super::gpu_scene::Scene::default();
            paint(&mut Canvas::gpu(32, 80, 1.0, &mut scene));
            let super::super::gpu_scene::Command::Draw(quad) = &scene.commands[0] else {
                panic!("a rectangle is drawn");
            };
            assert_eq!(quad.rect.clamped(quad.clip), rect(4, 20, 24, 36));
            assert_eq!(quad.clip, rect(4, 20, 24, 36));
        }
    }

    #[test]
    fn a_scrolled_card_clip_limits_pixels_and_restores_the_outer_canvas() {
        use crate::paint::{fill_rect, gpu_scene, Area, Color};
        let area = Area {
            x: 2,
            y: 3,
            width: 4,
            height: 3,
        };
        let mut pixels = vec![0; 10 * 10 * 4];
        let mut canvas = Canvas::over(&mut pixels, 10, 10, 1.0);
        canvas.clipped(area, |canvas| {
            fill_rect(canvas, 0, 0, 10, 10, Color(1, 2, 3))
        });
        assert_eq!(canvas.bounds(), rect(0, 0, 10, 10));
        for y in 0..10 {
            for x in 0..10 {
                let start = (y * 10 + x) * 4;
                assert_eq!(
                    pixels[start..start + 4] != [0; 4],
                    (2..6).contains(&x) && (3..6).contains(&y)
                );
            }
        }
        let mut scene = gpu_scene::Scene::default();
        let mut canvas = Canvas::gpu(10, 10, 1.0, &mut scene);
        canvas.clipped(area, |canvas| {
            fill_rect(canvas, 0, 0, 10, 10, Color(1, 2, 3))
        });
        assert!(scene.commands.iter().all(|command| match command {
            gpu_scene::Command::Draw(quad) => quad.clip == rect(2, 3, 6, 6),
            _ => true,
        }));
    }

    #[test]
    fn a_region_inside_another_adds_nothing() {
        let mut damage = Damage::none();
        damage.add(rect(0, 0, 100, 100));
        damage.add(rect(10, 10, 20, 20));
        assert_eq!(damage.rects(), [rect(0, 0, 100, 100)]);
    }

    #[test]
    fn a_region_swallowing_another_replaces_it() {
        let mut damage = Damage::none();
        damage.add(rect(10, 10, 20, 20));
        damage.add(rect(30, 30, 40, 40));
        damage.add(rect(0, 0, 100, 100));
        assert_eq!(damage.rects(), [rect(0, 0, 100, 100)]);
    }

    #[test]
    fn distant_regions_stay_apart_until_the_fixed_number_is_used_up() {
        let mut damage = Damage::none();
        for index in 0..MAX_DAMAGE_RECTS as i32 {
            damage.add(rect(index * 1000, 0, index * 1000 + 10, 10));
        }
        assert_eq!(damage.rects().len(), MAX_DAMAGE_RECTS);
        // One more joins the region it wastes the fewest pixels beside, which
        // is the one it stands next to rather than the far end of the window.
        damage.add(rect(15, 0, 25, 10));
        assert_eq!(damage.rects().len(), MAX_DAMAGE_RECTS);
        assert!(damage.rects().contains(&rect(0, 0, 25, 10)));
        assert!(damage.contains(20, 5));
        assert!(!damage.contains(500, 5));
    }

    #[test]
    fn regions_never_overlap_one_another() {
        // Not every drawing call is idempotent, so a pixel in two regions
        // would be composited or dimmed twice.
        let mut damage = Damage::none();
        for rect in [
            rect(0, 0, 100, 100),
            rect(50, 50, 150, 150),
            rect(400, 0, 500, 20),
            rect(600, 600, 700, 700),
            rect(800, 0, 900, 10),
            rect(10, 10, 890, 20),
        ] {
            damage.add(rect);
            for (first, held) in damage.rects().iter().enumerate() {
                for other in &damage.rects()[first + 1..] {
                    assert!(
                        !held.intersects(*other),
                        "{held:?} and {other:?} share pixels: {:?}",
                        damage.rects()
                    );
                }
            }
        }
        assert!(
            damage.contains(75, 75),
            "the regions still cover what changed"
        );
        assert!(damage.contains(650, 650));
    }

    #[test]
    fn a_row_answers_only_the_regions_crossing_it() {
        let mut damage = Damage::none();
        damage.add(rect(0, 0, 10, 10));
        damage.add(rect(100, 5, 110, 20));
        assert_eq!(damage.row_spans(2).iter().collect::<Vec<_>>(), [(0, 10)]);
        assert_eq!(
            damage.row_spans(7).iter().collect::<Vec<_>>(),
            [(0, 10), (100, 110)]
        );
        assert_eq!(
            damage.row_spans(15).iter().collect::<Vec<_>>(),
            [(100, 110)]
        );
        assert_eq!(damage.row_spans(40).iter().count(), 0);
    }

    #[test]
    fn a_plan_taken_at_another_size_answers_nothing() {
        let mut plan = FramePlan::default();
        let mut other = FramePlan::default();
        plan.begin(FrameGeometry::new(100, 100, 1.0));
        other.begin(FrameGeometry::new(100, 100, 2.0));
        assert!(plan.damage_since(&other).is_none());
        assert!(FramePlan::default().damage_since(&plan).is_none());
    }

    #[test]
    fn only_the_calls_that_changed_are_damaged() {
        let geometry = FrameGeometry::new(200, 200, 1.0);
        let mut before = FramePlan::default();
        before.begin(geometry);
        let mut after = FramePlan::default();
        after.begin(geometry);
        for (plan, signature) in [(&mut before, 7), (&mut after, 7)] {
            plan.push(PlannedDraw {
                bounds: rect(0, 0, 200, 200),
                signature,
            });
        }
        before.push(PlannedDraw {
            bounds: rect(10, 10, 20, 20),
            signature: 1,
        });
        after.push(PlannedDraw {
            bounds: rect(10, 10, 20, 20),
            signature: 2,
        });
        let damage = after.damage_since(&before).unwrap();
        assert_eq!(damage.rects(), [rect(10, 10, 20, 20)]);
    }

    #[test]
    fn a_call_that_moved_damages_where_it_was_and_where_it_is() {
        let geometry = FrameGeometry::new(200, 200, 1.0);
        let mut before = FramePlan::default();
        before.begin(geometry);
        before.push(PlannedDraw {
            bounds: rect(0, 0, 10, 10),
            signature: 1,
        });
        let mut after = FramePlan::default();
        after.begin(geometry);
        after.push(PlannedDraw {
            bounds: rect(100, 100, 110, 110),
            signature: 1,
        });
        let damage = after.damage_since(&before).unwrap();
        assert!(damage.contains(5, 5), "the pixels it left behind");
        assert!(damage.contains(105, 105), "the pixels it moved onto");
    }

    #[test]
    fn a_frame_with_more_calls_damages_all_of_them() {
        let geometry = FrameGeometry::new(200, 200, 1.0);
        let mut before = FramePlan::default();
        before.begin(geometry);
        let mut after = FramePlan::default();
        after.begin(geometry);
        after.push(PlannedDraw {
            bounds: rect(40, 40, 60, 60),
            signature: 1,
        });
        assert!(after.damage_since(&before).unwrap().contains(50, 50));
        assert!(before.damage_since(&after).unwrap().contains(50, 50));
    }

    #[test]
    fn an_identical_frame_damages_nothing() {
        let geometry = FrameGeometry::new(200, 200, 1.0);
        let mut before = FramePlan::default();
        before.begin(geometry);
        let mut after = FramePlan::default();
        after.begin(geometry);
        for plan in [&mut before, &mut after] {
            plan.push(PlannedDraw {
                bounds: rect(0, 0, 200, 200),
                signature: 3,
            });
        }
        assert!(after.damage_since(&before).unwrap().is_empty());
    }

    #[test]
    fn a_signature_separates_the_arguments_it_folds() {
        assert_ne!(
            Signature::of(call::FILL).color(Color(1, 2, 3)).value(),
            Signature::of(call::FILL_RECT).color(Color(1, 2, 3)).value()
        );
        assert_ne!(
            Signature::of(call::TEXT).text("ab").text("c").value(),
            Signature::of(call::TEXT).text("a").text("bc").value()
        );
        assert_ne!(
            Signature::of(call::BLEND_SHAPE).f32(1.0).value(),
            Signature::of(call::BLEND_SHAPE).f32(1.000_001).value()
        );
        assert_eq!(
            Signature::of(call::TEXT).text("hello").value(),
            Signature::of(call::TEXT).text("hello").value()
        );
    }

    #[test]
    fn a_planning_pass_records_every_call_and_paints_none() {
        let mut plan = FramePlan::default();
        let mut canvas = Canvas::planning(64, 32, 1.0, &mut plan);
        assert!(canvas.skip(rect(0, 0, 64, 32), 11));
        assert!(canvas.skip(rect(8, 8, 16, 16), 22));
        assert!(!canvas.paints(10, 10));
        assert_eq!(canvas.row_spans(10).iter().count(), 0);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan.geometry(), Some(FrameGeometry::new(64, 32, 1.0)));
    }

    #[test]
    fn a_repainting_pass_skips_calls_outside_the_damage() {
        let mut plan = FramePlan::default();
        {
            let mut canvas = Canvas::planning(64, 32, 1.0, &mut plan);
            canvas.skip(rect(0, 0, 64, 32), 11);
            canvas.skip(rect(40, 0, 50, 10), 22);
        }
        let mut pixels = vec![0u8; 64 * 32 * 4];
        let damage = Damage::whole(rect(0, 0, 8, 8));
        let mut canvas = Canvas::repainting(&mut pixels, 64, 32, 1.0, &plan, damage);
        assert!(!canvas.skip(rect(0, 0, 64, 32), 11), "the background");
        assert!(canvas.skip(rect(40, 0, 50, 10), 22), "far from the damage");
        assert!(!canvas.diverged());
        assert!(canvas.paints(1, 1));
        assert!(!canvas.paints(20, 1));
    }

    #[test]
    fn a_pass_drawing_something_the_plan_did_not_is_reported() {
        let mut plan = FramePlan::default();
        {
            let mut canvas = Canvas::planning(64, 32, 1.0, &mut plan);
            canvas.skip(rect(0, 0, 64, 32), 11);
        }
        let mut pixels = vec![0u8; 64 * 32 * 4];
        let mut canvas = Canvas::repainting(
            &mut pixels,
            64,
            32,
            1.0,
            &plan,
            Damage::whole(rect(0, 0, 64, 32)),
        );
        canvas.skip(rect(0, 0, 64, 32), 99);
        assert!(canvas.diverged());
    }

    #[test]
    fn a_call_is_clipped_to_the_buffer_before_it_is_planned() {
        let mut plan = FramePlan::default();
        {
            let mut canvas = Canvas::planning(64, 32, 1.0, &mut plan);
            canvas.skip(rect(-100, -100, 1000, 1000), 5);
        }
        assert_eq!(
            plan.get(0),
            Some(PlannedDraw {
                bounds: rect(0, 0, 64, 32),
                signature: 5,
            })
        );
    }
}
