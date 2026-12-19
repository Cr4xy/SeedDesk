//! Rasterizes unit-square [0..1] (y-down) icons into buffer-pixel SDF masks with 1 px edge
//! softness, matching glyph rendering.
//! Thread-local cache keys by (picture, theme style, size) with an eviction ceiling to prevent
//! resize leaks; use Sketch + draw_once/draw_at for animated/subpixel shapes.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use seeddesk_ui::appearance::icon_set::raster::{self, Frame, Pixels, Softening};
use seeddesk_ui::appearance::icon_set::{Icon, Style};
use seeddesk_ui::appearance::theme::PagePictures;

use crate::canvas::Canvas;
use crate::geom::Rect;

pub use seeddesk_ui::appearance::icon_set::{CommandIcon, Common, Page, Picture, Sketch};

/// Unified handle for shared (Common) or app-local (&'static OwnPicture) icons so widgets stay
/// Copy/Eq/Hash without allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnyPicture {
    Common(Common),
    Own(&'static dyn OwnPicture),
}

impl From<Common> for AnyPicture {
    fn from(common: Common) -> Self {
        Self::Common(common)
    }
}

impl Picture for AnyPicture {
    fn sketch(&self, sketch: &mut Sketch) {
        match self {
            Self::Common(common) => common.sketch(sketch),
            Self::Own(own) => own.sketch_own(sketch),
        }
    }
}

/// An app's own [`Picture`], held where its type cannot be named. Every
/// picture that can be printed with `{:?}` and read from any thread is one;
/// nothing implements this by hand.
pub trait OwnPicture: Any + std::fmt::Debug + Sync {
    fn sketch_own(&self, sketch: &mut Sketch);
    fn same_as(&self, other: &dyn OwnPicture) -> bool;
    fn hash_own(&self, state: &mut dyn Hasher);
}

impl<P: Picture + std::fmt::Debug + Sync> OwnPicture for P {
    fn sketch_own(&self, sketch: &mut Sketch) {
        self.sketch(sketch);
    }

    fn same_as(&self, other: &dyn OwnPicture) -> bool {
        (other as &dyn Any).downcast_ref::<P>() == Some(self)
    }

    fn hash_own(&self, mut state: &mut dyn Hasher) {
        TypeId::of::<P>().hash(&mut state);
        self.hash(&mut state);
    }
}

impl PartialEq for dyn OwnPicture {
    fn eq(&self, other: &Self) -> bool {
        self.same_as(other)
    }
}

impl Eq for dyn OwnPicture {}

impl Hash for dyn OwnPicture {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_own(state);
    }
}

/// Per-thread pixel cache cap (4 MiB): 50 icons at 2x scale take <0.5 MiB, bounding memory during
/// continuous window resizes.
const KEPT_BYTES: usize = 4 << 20;

/// How many pictures one thread keeps, whatever their size: a ceiling on the
/// bookkeeping as [`KEPT_BYTES`] is one on the pixels.
const KEPT_PICTURES: usize = 1024;

fn pixels(rect: Rect) -> Pixels {
    Pixels::new(rect.x, rect.y, rect.width, rect.height)
}

fn square_in(canvas: &Canvas, area: Rect) -> Option<Rect> {
    let box_ = canvas.device(area);
    let side = box_.width.min(box_.height);
    (side > 0).then(|| Rect::centred_in(box_, side, side))
}

/// Draws picture centered in the largest square within area, tinting uncoloured layers with colour
/// (layers with their own colour keep it).
pub fn draw<P: Picture>(canvas: &mut Canvas, area: Rect, picture: &P, colour: u32) {
    draw_faded(canvas, area, picture, colour, 1.0);
}

pub fn draw_faded<P: Picture>(
    canvas: &mut Canvas,
    area: Rect,
    picture: &P,
    colour: u32,
    alpha: f64,
) {
    let Some(square) = square_in(canvas, area) else {
        return;
    };
    if alpha <= 0.0 || square.intersect(canvas.reach()).is_empty() {
        return;
    }
    let style = Style::current();
    SHELF.with(|shelf| {
        let mut shelf = shelf.borrow_mut();
        for (own, mask) in shelf.layers(picture, style, square.width) {
            canvas.stamp_faded(
                square.x,
                square.y,
                square.width,
                mask,
                own.unwrap_or(colour),
                alpha,
            );
        }
    });
}

/// Draws a shared Icon in colour; Picture-backed members use the thread cache, while shell-custom
/// members rasterize each call.
pub fn draw_member(canvas: &mut Canvas, area: Rect, member: Icon, colour: u32) {
    draw_member_faded(canvas, area, member, colour, 1.0);
}

pub fn draw_member_faded(canvas: &mut Canvas, area: Rect, member: Icon, colour: u32, alpha: f64) {
    match member {
        Icon::Common(common) => draw_faded(canvas, area, &common, colour, alpha),
        Icon::Page(page) => draw_faded(canvas, area, &page, colour, alpha),
        _ => {
            let Some(square) = square_in(canvas, area) else {
                return;
            };
            if alpha <= 0.0 || square.intersect(canvas.reach()).is_empty() {
                return;
            }
            let mask = raster::mask(
                &member.design(&Style::current()),
                square.width,
                Softening::Distance,
            );
            canvas.stamp_faded(square.x, square.y, square.width, &mask, colour, alpha);
        }
    }
}

#[must_use]
pub fn page_pictures_are_marks() -> bool {
    seeddesk_ui::appearance::theme::with(|theme| theme.icons.page_pictures) == PagePictures::Marks
}

pub fn draw_artwork(
    canvas: &mut Canvas,
    area: Rect,
    artwork: &crate::picture::Picture,
    mark: Icon,
    colour: u32,
) {
    if page_pictures_are_marks() {
        draw_member(canvas, area, mark, colour);
    } else {
        canvas.picture(area, artwork);
    }
}

/// Draws an uncached Sketch centered in area (for per-frame shapes); measures only pixels within
/// the canvas clip.
pub fn draw_once(canvas: &mut Canvas, area: Rect, sketch: &Sketch, colour: u32) {
    if let Some(square) = square_in(canvas, area) {
        lay(canvas, Frame::of(pixels(square)), sketch, colour, 1.0);
    }
}

/// Uncached draw at subpixel logical-pixel top-left origin and size side (e.g., arrowheads along a
/// line).
pub fn draw_at(
    canvas: &mut Canvas,
    origin: (f64, f64),
    side: f64,
    sketch: &Sketch,
    colour: u32,
    alpha: f64,
) {
    let scale = f64::from(canvas.scale());
    let frame = Frame {
        x: origin.0 * scale,
        y: origin.1 * scale,
        side: side * scale,
    };
    if !(frame.side > 0.0 && frame.x.is_finite() && frame.y.is_finite() && frame.side.is_finite()) {
        return;
    }
    lay(canvas, frame, sketch, colour, alpha);
}

fn lay(canvas: &mut Canvas, frame: Frame, sketch: &Sketch, colour: u32, alpha: f64) {
    if alpha <= 0.0 {
        return;
    }
    let reach = pixels(canvas.reach());
    let sketch = sketch.styled();
    let colours: Vec<Option<u32>> = raster::layers(&sketch).collect();
    for (index, own) in colours.into_iter().enumerate() {
        let ink = own.unwrap_or(colour);
        raster::raster_layer(&sketch, index, frame, reach, |y, x, coverage| {
            let width = i32::try_from(coverage.len()).unwrap_or(0);
            canvas.stamp_faded(x, y, width, coverage, ink, alpha);
        });
    }
}

/// Test helper: rasterizes all layers of picture into a side*side row-major u8 coverage mask
/// without caching.
#[must_use]
pub fn coverage<P: Picture>(picture: &P, side: i32) -> Vec<u8> {
    let mut sketch = Sketch::new();
    picture.sketch(&mut sketch);
    raster::sketch_mask(&sketch, side)
}

struct Kept {
    picture: Box<dyn Any>,
    layers: Vec<(Option<u32>, Vec<u8>)>,
    used: u64,
}

impl Kept {
    fn bytes(&self) -> usize {
        self.layers.iter().map(|(_, mask)| mask.len()).sum()
    }
}

#[derive(Default)]
struct Shelf {
    /// Under the picture's type, a hash of it, the style the set was drawn
    /// in, and the size it was drawn at; several pictures may share a hash,
    /// and the picture itself says which.
    kept: HashMap<(TypeId, u64, Style, i32), Vec<Kept>>,
    pictures: usize,
    bytes: usize,
    clock: u64,
    #[cfg(test)]
    rasterized: u64,
}

thread_local! {
    static SHELF: RefCell<Shelf> = RefCell::new(Shelf::default());
}

impl Shelf {
    fn layers<P: Picture>(
        &mut self,
        picture: &P,
        style: Style,
        side: i32,
    ) -> &[(Option<u32>, Vec<u8>)] {
        self.clock += 1;
        let clock = self.clock;
        let mut hasher = DefaultHasher::new();
        picture.hash(&mut hasher);
        let key = (TypeId::of::<P>(), hasher.finish(), style, side);
        let found = self.kept.get(&key).and_then(|bucket| {
            bucket
                .iter()
                .position(|kept| kept.picture.downcast_ref::<P>() == Some(picture))
        });
        let index = if let Some(index) = found {
            index
        } else {
            let mut sketch = Sketch::under(style);
            picture.sketch(&mut sketch);
            let sketch = sketch.styled();
            let colours: Vec<Option<u32>> = raster::layers(&sketch).collect();
            let kept = Kept {
                picture: Box::new(picture.clone()),
                layers: colours
                    .into_iter()
                    .enumerate()
                    .map(|(layer, colour)| (colour, raster::rasterized(&sketch, layer, side)))
                    .collect(),
                used: clock,
            };
            #[cfg(test)]
            {
                self.rasterized += 1;
            }
            self.make_room(kept.bytes());
            self.bytes += kept.bytes();
            self.pictures += 1;
            let bucket = self.kept.entry(key).or_default();
            bucket.push(kept);
            bucket.len() - 1
        };
        let bucket = self.kept.get_mut(&key).expect("the picture was just kept");
        bucket[index].used = clock;
        &bucket[index].layers
    }

    fn make_room(&mut self, incoming: usize) {
        while self.pictures > 0
            && (self.bytes + incoming > KEPT_BYTES || self.pictures + 1 > KEPT_PICTURES)
        {
            let Some((key, index)) = self
                .kept
                .iter()
                .flat_map(|(key, bucket)| {
                    bucket
                        .iter()
                        .enumerate()
                        .map(move |(index, kept)| (kept.used, *key, index))
                })
                .min_by_key(|(used, ..)| *used)
                .map(|(_, key, index)| (key, index))
            else {
                return;
            };
            if let Some(bucket) = self.kept.get_mut(&key) {
                let gone = bucket.swap_remove(index);
                self.bytes -= gone.bytes();
                self.pictures -= 1;
                if bucket.is_empty() {
                    self.kept.remove(&key);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};

    use super::{
        coverage, draw, draw_artwork, draw_at, draw_faded, draw_member, draw_once, AnyPicture,
        Common, Picture, Sketch, SHELF,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;

    const BACKGROUND: u32 = 0xff00_0000;
    const INK: u32 = 0xffff_ffff;

    #[derive(Clone)]
    struct Drawn(&'static str, fn(&mut Sketch));

    impl PartialEq for Drawn {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl Eq for Drawn {}

    impl Hash for Drawn {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    impl Picture for Drawn {
        fn sketch(&self, sketch: &mut Sketch) {
            (self.1)(sketch);
        }
    }

    fn at(mask: &[u8], side: i32, x: i32, y: i32) -> u8 {
        mask[(y * side + x) as usize]
    }

    fn ink(mask: &[u8]) -> usize {
        mask.iter().filter(|value| **value > 0).count()
    }

    fn painted(width: i32, height: i32, scale: i32, paint: impl FnOnce(&mut Canvas)) -> Vec<u32> {
        let mut bytes = vec![0_u8; (width * height * scale * scale * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, width * scale, height * scale, scale);
        canvas.clear(BACKGROUND);
        paint(&mut canvas);
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect()
    }

    fn pictures_rasterized() -> u64 {
        SHELF.with(|shelf| shelf.borrow().rasterized)
    }

    #[test]
    fn a_stroke_has_a_soft_edge_rather_than_a_staircase() {
        let upright = Drawn("upright", |sketch| {
            sketch.stroke(&[(0.5, 0.2), (0.5, 0.8)], 0.144);
        });
        let mask = coverage(&upright, 24);
        assert_eq!(at(&mask, 24, 12, 10), 255);
        let edge: Vec<u8> = (12..18).map(|x| at(&mask, 24, x, 10)).collect();
        assert!(edge.windows(2).all(|pair| pair[0] >= pair[1]), "{edge:?}");
        assert!(
            edge.iter().any(|value| (1..255).contains(value)),
            "{edge:?}"
        );
        assert_eq!(edge[edge.len() - 1], 0);
    }

    #[test]
    fn a_run_of_strokes_joins_without_a_notch_or_a_seam() {
        let whole = Drawn("whole", |sketch| {
            sketch.stroke(&[(0.2, 0.5), (0.8, 0.5)], 0.2);
        });
        let joined = Drawn("joined", |sketch| {
            sketch.stroke(&[(0.2, 0.5), (0.35, 0.5), (0.5, 0.5), (0.8, 0.5)], 0.2);
        });
        assert_eq!(coverage(&whole, 32), coverage(&joined, 32));
        // Two strokes crossing are covered where they cross exactly as either
        // is on its own: the nearer of two distances, never the two added.
        let crossing = Drawn("crossing", |sketch| {
            sketch.stroke(&[(0.2, 0.5), (0.8, 0.5)], 0.2);
            sketch.stroke(&[(0.5, 0.2), (0.5, 0.8)], 0.2);
        });
        let mask = coverage(&crossing, 32);
        assert_eq!(at(&mask, 32, 16, 16), 255);
        assert_eq!(at(&mask, 32, 16, 13), at(&coverage(&whole, 32), 32, 16, 13));
    }

    #[test]
    fn a_cut_takes_its_shape_out_of_what_is_there() {
        let crescent = Drawn("crescent", |sketch| {
            sketch.disc((0.5, 0.5), 0.4);
            sketch.cut(|sketch| {
                sketch.disc((0.7, 0.4), 0.35);
            });
        });
        let mask = coverage(&crescent, 40);
        assert_eq!(at(&mask, 40, 28, 16), 0, "inside the bite is empty");
        assert_eq!(at(&mask, 40, 8, 26), 255, "the rest of the disc is not");
        assert_eq!(at(&mask, 40, 39, 39), 0, "and outside both is empty");
        let only = Drawn("only a cut", |sketch| {
            sketch.cut(|sketch| {
                sketch.disc((0.5, 0.5), 0.4);
            });
        });
        assert_eq!(ink(&coverage(&only, 20)), 0);
    }

    #[test]
    fn an_outline_need_not_be_convex_nor_written_one_way_round() {
        const L: [(f64, f64); 6] = [
            (0.1, 0.1),
            (0.4, 0.1),
            (0.4, 0.6),
            (0.9, 0.6),
            (0.9, 0.9),
            (0.1, 0.9),
        ];
        let forward = Drawn("forward", |sketch| {
            sketch.fill(&L);
        });
        let backward = Drawn("backward", |sketch| {
            let mut corners = L;
            corners.reverse();
            sketch.fill(&corners);
        });
        let mask = coverage(&forward, 40);
        assert_eq!(at(&mask, 40, 30, 10), 0, "the inside corner");
        assert_eq!(at(&mask, 40, 10, 10), 255, "the upright arm");
        assert_eq!(at(&mask, 40, 30, 30), 255, "the lying arm");
        assert_eq!(mask, coverage(&backward, 40));
    }

    #[test]
    fn angles_run_clockwise_from_straight_right() {
        let quarter = Drawn("quarter", |sketch| {
            sketch.band((0.5, 0.5), 0.4, 0.0, std::f64::consts::FRAC_PI_2, 0.1);
        });
        let mask = coverage(&quarter, 40);
        assert!(at(&mask, 40, 31, 31) > 200, "lower right");
        assert_eq!(at(&mask, 40, 8, 8), 0, "upper left");
        assert_eq!(at(&mask, 40, 31, 8), 0, "upper right");
        assert_eq!(at(&mask, 40, 8, 31), 0, "lower left");
    }

    #[test]
    fn a_round_end_reaches_past_where_the_arc_stops_and_a_cut_one_does_not() {
        let round = Drawn("round", |sketch| {
            sketch.arc((0.5, 0.5), 0.35, -1.0, 1.0, 0.2);
        });
        let cut = Drawn("cut", |sketch| {
            sketch.band((0.5, 0.5), 0.35, -1.0, 1.0, 0.2);
        });
        let round = coverage(&round, 80);
        let cut = coverage(&cut, 80);
        assert!(ink(&round) > ink(&cut));
        let (sin, cos) = 1.12_f64.sin_cos();
        let x = (40.0 + cos * 28.0) as i32;
        let y = (40.0 + sin * 28.0) as i32;
        assert!(at(&round, 80, x, y) > 128, "the round end covers it");
        assert_eq!(at(&cut, 80, x, y), 0, "the cut end stops short of it");
        assert_eq!(at(&round, 80, 68, 40), at(&cut, 80, 68, 40));
    }

    #[test]
    fn a_run_of_a_whole_turn_or_more_is_the_whole_ring() {
        let ring = Drawn("ring", |sketch| {
            sketch.ring((0.5, 0.5), 0.35, 0.1);
        });
        let over = Drawn("over", |sketch| {
            sketch.band((0.5, 0.5), 0.35, 2.0, 2.0 + 9.0, 0.1);
        });
        let nothing = Drawn("nothing", |sketch| {
            sketch.band((0.5, 0.5), 0.35, 1.0, 1.0, 0.1);
            sketch.arc((0.5, 0.5), 0.35, 1.0, 0.5, 0.1);
            sketch.arc((0.5, 0.5), 0.35, f64::NAN, 1.0, 0.1);
        });
        assert_eq!(coverage(&ring, 48), coverage(&over, 48));
        assert_eq!(ink(&coverage(&nothing, 48)), 0);
    }

    #[test]
    fn an_ellipse_is_drawn_as_wide_round_its_ends_as_along_its_sides() {
        let ellipse = Drawn("ellipse", |sketch| {
            sketch.ellipse((0.5, 0.5), (0.4, 0.15), 0.1);
        });
        let mask = coverage(&ellipse, 100);
        let run = |cells: Vec<u8>| cells.iter().filter(|value| **value > 128).count();
        let across_end = run((0..100).map(|x| at(&mask, 100, x, 50)).collect());
        let down_side = run((0..100).map(|y| at(&mask, 100, 50, y)).collect());
        assert!((18..=22).contains(&across_end), "{across_end}");
        assert!((18..=22).contains(&down_side), "{down_side}");
    }

    #[test]
    fn a_curve_runs_from_one_end_to_the_other_bending_towards_its_handles() {
        let curve = Drawn("curve", |sketch| {
            sketch.curve((0.1, 0.8), (0.1, 0.1), (0.9, 0.1), (0.9, 0.8), 0.08);
        });
        let mask = coverage(&curve, 50);
        assert!(at(&mask, 50, 5, 40) > 200, "it starts where it says");
        assert!(at(&mask, 50, 44, 40) > 200, "and ends where it says");
        assert!(at(&mask, 50, 25, 12) > 200, "bowed up towards its handles");
        assert_eq!(at(&mask, 50, 25, 40), 0, "not straight across");
    }

    #[test]
    fn what_is_kept_and_what_is_drawn_once_are_the_same_pixels() {
        fn heart(sketch: &mut Sketch) {
            sketch.curve((0.5, 0.3), (0.6, 0.0), (1.0, 0.3), (0.5, 0.85), 0.08);
            sketch.curve((0.5, 0.3), (0.4, 0.0), (0.0, 0.3), (0.5, 0.85), 0.08);
            sketch.colour(0xff40_80c0);
            sketch.disc((0.5, 0.45), 0.1);
        }
        let mut sketch = Sketch::new();
        heart(&mut sketch);
        for scale in [1, 2, 3] {
            let area = Rect::new(7, 3, 30, 22);
            let kept = painted(44, 30, scale, |canvas| {
                draw(canvas, area, &Drawn("heart", heart), INK);
            });
            let once = painted(44, 30, scale, |canvas| {
                draw_once(canvas, area, &sketch, INK);
            });
            assert_eq!(kept, once, "at {scale}x");
            assert!(kept.contains(&0xff40_80c0), "the layer kept its colour");
            assert!(kept.contains(&INK), "and the rest took the drawn one");
        }
    }

    #[test]
    fn a_picture_stands_in_the_middle_of_its_box_and_never_outside_it() {
        let plus = Drawn("plus", |sketch| {
            sketch.stroke(&[(0.5, 0.0), (0.5, 1.0)], 0.2);
            sketch.stroke(&[(0.0, 0.5), (1.0, 0.5)], 0.2);
        });
        for scale in [1, 2] {
            let area = Rect::new(10, 6, 40, 20);
            let pixels = painted(60, 32, scale, |canvas| draw(canvas, area, &plus, INK));
            let across = 60 * scale;
            let lit = |x: i32, y: i32| pixels[(y * across + x) as usize] != BACKGROUND;
            assert!(lit(30 * scale, 16 * scale), "the middle");
            assert!(!lit(18 * scale, 16 * scale), "the spare room to its left");
            assert!(!lit(42 * scale, 16 * scale), "and to its right");
            for y in 0..32 * scale {
                for x in 0..across {
                    if lit(x, y) {
                        assert!(
                            area.holds(
                                f64::from(x) / f64::from(scale),
                                f64::from(y) / f64::from(scale)
                            ),
                            "{x},{y} at {scale}x"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_denser_screen_gets_a_sharper_picture_rather_than_a_bigger_one() {
        let ring = Drawn("ring", |sketch| {
            sketch.ring((0.5, 0.5), 0.35, 0.1);
        });
        let lit = |pixels: Vec<u32>| pixels.iter().filter(|pixel| **pixel != BACKGROUND).count();
        let single = lit(painted(48, 48, 1, |canvas| {
            draw(canvas, Rect::new(0, 0, 48, 48), &ring, INK);
        }));
        let double = lit(painted(48, 48, 2, |canvas| {
            draw(canvas, Rect::new(0, 0, 48, 48), &ring, INK);
        }));
        let ratio = double as f64 / single as f64;
        assert!((3.4..4.2).contains(&ratio), "{ratio}");
    }

    #[test]
    fn nothing_is_drawn_where_the_canvas_is_clipped() {
        let block = Drawn("block", |sketch| {
            sketch.block((0.0, 0.0), (1.0, 1.0), 0.0);
        });
        let mut whole = Sketch::new();
        whole.block((0.0, 0.0), (1.0, 1.0), 0.0);
        let clip = Rect::new(4, 4, 6, 6);
        let kept = painted(20, 20, 1, |canvas| {
            canvas.clipped(clip, |canvas| {
                draw(canvas, Rect::new(0, 0, 20, 20), &block, INK)
            });
        });
        let once = painted(20, 20, 1, |canvas| {
            canvas.clipped(clip, |canvas| {
                draw_once(canvas, Rect::new(0, 0, 20, 20), &whole, INK);
            });
        });
        for pixels in [kept, once] {
            for y in 0..20 {
                for x in 0..20 {
                    let lit = pixels[(y * 20 + x) as usize] == INK;
                    assert_eq!(lit, clip.holds_pixel(x, y), "{x},{y}");
                }
            }
        }
        let empty = painted(20, 20, 1, |canvas| {
            draw(canvas, Rect::new(5, 5, 0, 9), &block, INK);
            draw_once(canvas, Rect::default(), &whole, INK);
        });
        assert!(empty.iter().all(|pixel| *pixel == BACKGROUND));
    }

    #[test]
    fn a_picture_drawn_again_at_the_same_size_is_rasterized_once() {
        let save = Drawn("save", |sketch| {
            sketch.disc((0.5, 0.5), 0.3);
        });
        let open = Drawn("open", |sketch| {
            sketch.ring((0.5, 0.5), 0.3, 0.1);
        });
        let before = pictures_rasterized();
        painted(40, 40, 1, |canvas| {
            draw(canvas, Rect::new(0, 0, 24, 24), &save, INK);
            draw(canvas, Rect::new(10, 10, 24, 24), &save, 0xff12_3456);
            draw(canvas, Rect::new(0, 0, 24, 24), &open, INK);
            draw(canvas, Rect::new(0, 0, 30, 30), &save, INK);
        });
        assert_eq!(
            pictures_rasterized() - before,
            3,
            "save at two sizes and open at one"
        );
        painted(40, 40, 1, |canvas| {
            draw(canvas, Rect::new(100, 100, 12, 12), &save, INK);
        });
        assert_eq!(pictures_rasterized() - before, 3);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Own {
        Ring,
        Bar,
    }

    impl Picture for Own {
        fn sketch(&self, sketch: &mut Sketch) {
            match self {
                Self::Ring => {
                    sketch.ring((0.5, 0.5), 0.3, 0.1);
                }
                Self::Bar => {
                    sketch.stroke(&[(0.2, 0.5), (0.8, 0.5)], 0.1);
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Other {
        Ring,
    }

    impl Picture for Other {
        fn sketch(&self, sketch: &mut Sketch) {
            Own::Ring.sketch(sketch);
        }
    }

    static OWN: [Own; 2] = [Own::Ring, Own::Bar];
    static OTHER: Other = Other::Ring;

    #[test]
    fn any_picture_draws_exactly_what_it_holds() {
        for (any, alone) in [
            (AnyPicture::Own(&OWN[0]), coverage(&Own::Ring, 24)),
            (AnyPicture::Own(&OWN[1]), coverage(&Own::Bar, 24)),
            (AnyPicture::from(Common::Save), coverage(&Common::Save, 24)),
        ] {
            assert_eq!(coverage(&any, 24), alone, "{any:?}");
        }
    }

    #[test]
    fn any_picture_is_the_same_picture_only_of_the_same_type_and_value() {
        use std::collections::hash_map::DefaultHasher;
        let hashed = |picture: AnyPicture| {
            let mut state = DefaultHasher::new();
            picture.hash(&mut state);
            state.finish()
        };
        let ring = AnyPicture::Own(&OWN[0]);
        let kept_elsewhere: &'static Own = &Own::Ring;
        assert_eq!(ring, AnyPicture::Own(kept_elsewhere));
        assert_eq!(hashed(ring), hashed(AnyPicture::Own(kept_elsewhere)));
        assert_ne!(ring, AnyPicture::Own(&OWN[1]));
        assert_ne!(ring, AnyPicture::Own(&OTHER));
        assert_ne!(ring, AnyPicture::from(Common::Save));
    }

    #[test]
    fn two_pictures_that_hash_alike_are_still_two_pictures() {
        #[derive(Clone, PartialEq, Eq)]
        struct Alike(u8);
        impl Hash for Alike {
            fn hash<H: Hasher>(&self, _: &mut H) {}
        }
        impl Picture for Alike {
            fn sketch(&self, sketch: &mut Sketch) {
                sketch.disc((0.5, 0.5), f64::from(self.0) / 10.0);
            }
        }
        let small = painted(20, 20, 1, |canvas| {
            draw(canvas, Rect::new(0, 0, 20, 20), &Alike(1), INK);
        });
        let large = painted(20, 20, 1, |canvas| {
            draw(canvas, Rect::new(0, 0, 20, 20), &Alike(4), INK);
        });
        let lit = |pixels: &[u32]| pixels.iter().filter(|pixel| **pixel != BACKGROUND).count();
        assert!(lit(&large) > lit(&small) * 4);
    }

    #[test]
    fn what_is_kept_stops_growing_at_its_ceiling_letting_go_of_the_oldest() {
        #[derive(Clone, PartialEq, Eq, Hash)]
        struct Dot(u8);
        impl Picture for Dot {
            fn sketch(&self, sketch: &mut Sketch) {
                sketch.disc((0.01, 0.01), 0.005 + f64::from(self.0) / 10_000.0);
            }
        }
        let side = 1100;
        let mut bytes = vec![0_u8; (side * side * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, side, side, 1);
        let before = pictures_rasterized();
        for dot in 0..6 {
            draw(&mut canvas, Rect::new(0, 0, side, side), &Dot(dot), INK);
        }
        let kept = SHELF.with(|shelf| shelf.borrow().bytes);
        assert!(kept <= super::KEPT_BYTES, "{kept}");
        assert_eq!(pictures_rasterized() - before, 6);
        draw(&mut canvas, Rect::new(0, 0, side, side), &Dot(5), INK);
        assert_eq!(pictures_rasterized() - before, 6);
        draw(&mut canvas, Rect::new(0, 0, side, side), &Dot(0), INK);
        assert_eq!(pictures_rasterized() - before, 7);
    }

    #[test]
    fn a_faded_picture_lies_part_of_the_way_over_what_is_under_it() {
        let block = Drawn("block", |sketch| {
            sketch.block((0.0, 0.0), (1.0, 1.0), 0.0);
        });
        let half = painted(10, 10, 1, |canvas| {
            draw_faded(canvas, Rect::new(0, 0, 10, 10), &block, INK, 0.5);
        });
        let channel = half[55] & 0xff;
        assert!((126..=129).contains(&channel), "{channel:#x}");
        let none = painted(10, 10, 1, |canvas| {
            draw_faded(canvas, Rect::new(0, 0, 10, 10), &block, INK, 0.0);
        });
        assert!(none.iter().all(|pixel| *pixel == BACKGROUND));
    }

    #[test]
    fn a_sketch_can_be_laid_on_a_square_between_pixels() {
        let mut dot = Sketch::new();
        dot.disc((0.5, 0.5), 0.25);
        let on = painted(20, 20, 1, |canvas| {
            draw_at(canvas, (0.0, 0.0), 19.0, &dot, INK, 1.0);
        });
        let between = painted(20, 20, 1, |canvas| {
            draw_at(canvas, (0.5, 0.0), 19.0, &dot, INK, 1.0);
        });
        let red = |pixels: &[u32], x: i32, y: i32| pixels[(y * 20 + x) as usize] & 0xff;
        // Nineteen across puts the middle of the dot halfway through column
        // nine; half a pixel along puts it on the edge between nine and ten.
        assert_eq!(red(&on, 9, 9), 255);
        assert!(
            red(&on, 14, 9) < red(&between, 14, 9),
            "the right edge moved"
        );
        assert!(red(&on, 4, 9) > red(&between, 4, 9), "and so did the left");
        let lit = |pixels: &[u32]| pixels.iter().filter(|pixel| **pixel != BACKGROUND).count();
        assert!(lit(&on).abs_diff(lit(&between)) < 10);
        let double = painted(20, 20, 2, |canvas| {
            draw_at(canvas, (0.5, 0.0), 19.0, &dot, INK, 1.0);
        });
        let ratio = lit(&double) as f64 / lit(&between) as f64;
        assert!((3.4..4.4).contains(&ratio), "{ratio}");
        let nothing = painted(20, 20, 1, |canvas| {
            draw_at(canvas, (2.0, 2.0), 0.0, &dot, INK, 1.0);
            draw_at(canvas, (f64::NAN, 2.0), 9.0, &dot, INK, 1.0);
            draw_at(canvas, (2.0, 2.0), 9.0, &dot, INK, 0.0);
        });
        assert!(nothing.iter().all(|pixel| *pixel == BACKGROUND));
    }

    #[test]
    fn a_picture_of_nothing_is_a_square_of_nothing_and_no_size_is_no_square() {
        let nothing = Drawn("nothing", |_| {});
        assert_eq!(coverage(&nothing, 8), vec![0; 64]);
        assert!(coverage(&nothing, 0).is_empty());
        let dot = Drawn("dot", |sketch| {
            sketch.disc((0.5, 0.5), 0.2);
        });
        assert!(coverage(&dot, -3).is_empty());
    }

    /// Original with its `icons` part edited, published beside the
    /// preferences as the generation publishes the chosen theme, adopted for
    /// as long as the guard is held.
    fn adopting_icons(edit: impl FnOnce(&mut seeddesk_ui::appearance::theme::Icons)) -> impl Drop {
        struct Restore(seeddesk_ui::appearance::Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                seeddesk_ui::appearance::adopt(self.0.clone());
            }
        }
        let restore = Restore(seeddesk_ui::appearance::current());
        let mut theme = seeddesk_ui::appearance::theme::Theme::original();
        edit(&mut theme.icons);
        let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
        snapshot.theme = Some(std::sync::Arc::new(
            seeddesk_ui::appearance::theme::Published {
                accent: snapshot.preferences.accent,
                theme,
            },
        ));
        seeddesk_ui::appearance::adopt(snapshot);
        restore
    }

    fn every_picture(side: i32) -> Vec<u32> {
        let count = Common::ALL.len() as i32;
        let pixels = painted(side * count, side, 1, |canvas| {
            for (index, picture) in Common::ALL.iter().enumerate() {
                draw(
                    canvas,
                    Rect::new(index as i32 * side, 0, side, side),
                    picture,
                    INK,
                );
            }
        });
        let bytes: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| pixel.to_le_bytes())
            .collect();
        crate::frame_png::keep(&bytes, side * count, side, 1);
        pixels
    }

    fn lit(pixels: &[u32]) -> u64 {
        pixels.iter().map(|pixel| u64::from(*pixel & 0xff)).sum()
    }

    #[test]
    fn the_theme_s_icon_style_redraws_every_picture_and_original_draws_it_as_before() {
        use seeddesk_ui::appearance::theme::{IconCorners, IconFill};
        let designed = every_picture(24);
        {
            let _style = adopting_icons(|icons| icons.stroke = 1.8);
            let heavy = every_picture(24);
            assert!(lit(&heavy) > lit(&designed) + lit(&designed) / 5);
        }
        {
            let _style = adopting_icons(|icons| icons.corners = IconCorners::Cut);
            assert_ne!(every_picture(24), designed, "every corner and end is cut");
        }
        {
            let _style = adopting_icons(|icons| icons.fill = IconFill::Outline);
            assert!(
                lit(&every_picture(24)) < lit(&designed),
                "solids are hollowed"
            );
        }
        {
            let _style = adopting_icons(|icons| {
                icons.stroke = 1.4;
                icons.corners = IconCorners::Cut;
                icons.fill = IconFill::Outline;
            });
            assert_ne!(every_picture(24), designed);
        }
        // What is kept is kept per style, so Original is drawn exactly as it
        // was however many styles were drawn in between.
        assert_eq!(every_picture(24), designed);
    }

    #[test]
    fn a_page_picture_is_its_artwork_or_its_mark_as_the_theme_says() {
        use seeddesk_ui::appearance::icon_set::{Icon, Page};
        use seeddesk_ui::appearance::theme::PagePictures;
        const TILE: u32 = 0xff33_66aa;
        let artwork =
            crate::picture::Picture::new(64, 64, vec![TILE; 64 * 64]).expect("a whole picture");
        let area = Rect::new(4, 4, 24, 24);
        let page = Icon::Page(Page::Time);
        let shown = || {
            painted(32, 32, 1, |canvas| {
                draw_artwork(canvas, area, &artwork, page, INK);
            })
        };
        let as_artwork = shown();
        let picture = painted(32, 32, 1, |canvas| canvas.picture(area, &artwork));
        assert_eq!(as_artwork, picture);
        let _marks = adopting_icons(|icons| icons.page_pictures = PagePictures::Marks);
        let as_mark = shown();
        let mark = painted(32, 32, 1, |canvas| draw_member(canvas, area, page, INK));
        assert_eq!(as_mark, mark);
        assert!(!as_mark.contains(&TILE));
        assert!(as_mark.contains(&INK));
        let close = painted(32, 32, 1, |canvas| {
            draw_member(canvas, area, Icon::Close, INK)
        });
        assert!(close.iter().any(|pixel| *pixel != BACKGROUND));
    }

    /// Every picture of the set side by side, which is the frame to look at
    /// when `SEEDDESK_APP_FRAME_DIR` asks for pictures.
    #[test]
    fn every_picture_draws_on_a_strip_of_its_own() {
        for (side, scale) in [(48, 1), (24, 2), (16, 1)] {
            let count = Common::ALL.len() as i32;
            let width = side * count;
            let mut bytes = vec![0_u8; (width * side * scale * scale * 4) as usize];
            let mut canvas = Canvas::new(&mut bytes, width * scale, side * scale, scale);
            canvas.clear(0xff20_2530);
            for (index, picture) in Common::ALL.iter().enumerate() {
                let area = Rect::new(index as i32 * side, 0, side, side).inset(side / 8);
                draw(&mut canvas, area, picture, 0xffe8_ecf4);
            }
            for index in 0..count {
                let lit = (index * side * scale..(index + 1) * side * scale)
                    .flat_map(|x| (0..side * scale).map(move |y| (x, y)))
                    .filter(|(x, y)| canvas.pixel(*x, *y) != 0xff20_2530)
                    .count();
                assert!(lit > 0, "{:?} drew nothing", Common::ALL[index as usize]);
            }
            crate::frame_png::keep(&bytes, width * scale, side * scale, scale);
        }
    }
}
