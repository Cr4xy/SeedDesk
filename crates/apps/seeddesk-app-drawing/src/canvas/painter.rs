//! Painter implementation mapping skin operations to legacy Canvas primitives
//! (Canvas::fill_outlined, Canvas::tick) for pixel-exact standard shapes, and skin::geometry for
//! non-standard shapes.
//! High contrast maps Part::Edge/Mark to Ink::Edge and Part::Ground/State by box size unless
//! overridden by an enclosing Canvas::inked.

use std::cell::RefCell;

use seeddesk_ui::appearance::icon_set::Style;
use seeddesk_ui::appearance::skin::geometry::{coverage, polygon_bounds, polygon_distance};
use seeddesk_ui::appearance::skin::{
    Align, Area, Corner, Fill, Icon, Image, Painter, Part, Point, Shaped, Text,
};
use seeddesk_ui::appearance::theme::{Color, FaceRole};
use seeddesk_ui::appearance::Ink;

use super::{blend_table, laid_over, mark_trusted_span, Canvas};
use crate::geom::Rect;
use crate::icon::{self, Common, Sketch};

impl Canvas<'_> {
    pub fn skin_faded<T>(&mut self, strength: f64, draw: impl FnOnce(&mut Self) -> T) -> T {
        let faded = self.strength * strength;
        let outer = std::mem::replace(&mut self.strength, faded);
        let result = draw(self);
        self.strength = outer;
        result
    }

    fn as_part<T>(&mut self, draw: impl FnOnce(&mut Self) -> T) -> T {
        match self.part {
            Part::Ground | Part::State => draw(self),
            Part::Edge | Part::Mark => self.with_default_ink(Ink::Edge, draw),
            Part::Label => self.with_default_ink(Ink::Text, draw),
        }
    }

    fn straight(&self, color: Color) -> (u32, f64) {
        (
            color.with_alpha(0xff).argb(),
            f64::from(color.alpha()) / 255.0 * self.strength,
        )
    }

    fn drawn_whole(shaped: &Shaped) -> Option<i32> {
        let radius = shaped.uniform_radius()?;
        let fill = shaped.fill.solid()?;
        let whole = |value: f32| value.fract() == 0.0 && value >= 0.0;
        let edge_whole = shaped
            .edge
            .is_none_or(|edge| whole(edge.width) && edge.color.alpha() == 0xff);
        (whole(radius) && fill.alpha() == 0xff && edge_whole).then_some(radius as i32)
    }

    fn drawn_as_tab(shaped: &Shaped) -> Option<i32> {
        let [Corner::Round(left), Corner::Round(right), Corner::Square, Corner::Square] =
            shaped.corners.0
        else {
            return None;
        };
        let fill = shaped.fill.solid()?;
        (left == right
            && left.fract() == 0.0
            && left > 0.0
            && fill.alpha() == 0xff
            && shaped.edge.is_none()
            && shaped.glow.is_none())
        .then_some(left as i32)
    }

    /// Map fill and outline separately before the coverage calculation
    /// mixes their contributions at the seam. An enclosing ink still wins.
    fn contrasted_box(&self, mut shaped: Shaped) -> Shaped {
        let present = |color: Color, ink| {
            Color::from_argb(seeddesk_ui::appearance::presented_argb(
                color.argb(),
                self.ink.unwrap_or(ink),
            ))
        };
        let face = match shaped.fill {
            Fill::Linear { colors, .. } | Fill::Radial { colors, .. } => colors[0],
            Fill::Solid(color) => color,
        };
        shaped.fill = Fill::Solid(present(face, Ink::Fill));
        if let Some(edge) = &mut shaped.edge {
            edge.color = present(edge.color, Ink::Edge);
        }
        shaped.glow = None;
        shaped
    }

    fn paint_presented_span(
        &mut self,
        y: i32,
        left: i32,
        right: i32,
        colour: u32,
        alpha: f64,
        table: Option<&[[u8; 256]; 4]>,
    ) {
        if alpha <= 0.0 || left >= right {
            return;
        }
        let Some(row) = self.row(y, left, right) else {
            return;
        };
        if alpha >= 1.0 {
            let bytes = colour.to_le_bytes();
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&bytes);
            }
            return;
        }
        if let Some([blue, green, red, opacity]) = table {
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel[0] = blue[usize::from(pixel[0])];
                pixel[1] = green[usize::from(pixel[1])];
                pixel[2] = red[usize::from(pixel[2])];
                pixel[3] = opacity[usize::from(pixel[3])];
            }
        } else {
            for pixel in row.as_chunks_mut::<4>().0 {
                laid_over(pixel, colour, alpha);
            }
        }
    }

    fn measured_span(&mut self, shaped: &Shaped, y: i32, left: i32, right: i32, pixel: f32) {
        if left >= right {
            return;
        }
        let strength = self.strength;
        let buffer_key = self.bytes.as_ptr() as usize;
        let (canvas_width, canvas_height, content) = (self.width, self.height, self.content);
        let start_x = left.max(self.clip.x);
        let Some((start_pixel, row)) = self.row_unmarked(y, left, right) else {
            return;
        };
        let py = (y as f32 + 0.5) * pixel;
        let mut trusted_run: Option<(usize, usize)> = None;
        for (index, drawn) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = start_x + index as i32;
            let point = Point::new((x as f32 + 0.5) * pixel, py);
            let [red, green, blue, alpha] = shaped.at(point, pixel);
            if alpha <= 0.0 {
                if let Some((run_start, run_len)) = trusted_run.take() {
                    mark_trusted_span(buffer_key, canvas_width, canvas_height, run_start, run_len);
                }
                continue;
            }
            let byte = |channel: f32| u32::from(super::byte(f64::from(channel) * 255.0));
            let colour = 0xff00_0000 | (byte(red) << 16) | (byte(green) << 8) | byte(blue); // theme-ratchet: content
            laid_over(drawn, colour, f64::from(alpha) * strength);
            if !content {
                match &mut trusted_run {
                    Some((_, run_len)) => *run_len += 1,
                    None => trusted_run = Some((start_pixel + index, 1)),
                }
            }
        }
        if let Some((run_start, run_len)) = trusted_run {
            mark_trusted_span(buffer_key, canvas_width, canvas_height, run_start, run_len);
        }
    }

    fn measured(&mut self, shaped: &Shaped) {
        let scale = self.scale;
        let pixel = 1.0 / scale as f32;
        let reach = shaped.reach(pixel);
        let device = |value: f32, up: bool| {
            let scaled = f64::from(value) * f64::from(scale);
            if up {
                super::ceil(scaled)
            } else {
                super::floor(scaled)
            }
        };
        let left = device(reach.left, false);
        let top = device(reach.top, false);
        let bounds = Rect::new(
            left,
            top,
            device(reach.right, true) - left,
            device(reach.bottom, true) - top,
        )
        .intersect(self.clip);
        let strength = self.strength;
        if bounds.is_empty() || strength <= 0.0 {
            return;
        }
        let box_bounds = seeddesk_ui::appearance::skin::geometry::Bounds::of(shaped.area);
        let half_w = box_bounds.width() * 0.5;
        let half_h = box_bounds.height() * 0.5;
        let corner_limit = half_w.min(half_h);
        let corner_size = |corner: Corner| match corner {
            Corner::Square => 0.0,
            Corner::Round(size) | Corner::Cut(size) | Corner::Scoop(size) => {
                size.clamp(0.0, corner_limit)
            }
        };
        let [tl, tr, br, bl] = shaped.corners.0.map(corner_size);
        let edge_width = shaped.edge.map_or(0.0, |edge| edge.width.max(0.0));
        // Margin past the outline where `coverage(outline + edge_width, pixel)` is guaranteed 1.0
        // (and past corner curves/cuts/scoops via `corner + interior_margin`), matching `shaped.at`
        // bit-for-bit.
        let eps = 1e-3 * pixel;
        let interior_margin = edge_width + 0.5 * pixel + eps;
        let solid_fill = shaped
            .fill
            .solid()
            .filter(|color| color.alpha() == u8::MAX || shaped.glow.is_none())
            .map(|color| {
                let colour = color.with_alpha(u8::MAX).argb();
                // Match `geometry::channels` f32 round-trip so translucent fills match bit-for-bit.
                let alpha = f64::from(f32::from(color.alpha()) / 255.0) * strength;
                let table = (alpha > 0.0 && alpha < 1.0).then(|| blend_table(colour, alpha));
                (colour, alpha, table)
            });
        let straight_edges = shaped.fill.solid().is_some() && shaped.glow.is_none();
        let scale_f = scale as f32;
        let span_for = |min_x: f32, max_x: f32| -> Option<(i32, i32)> {
            let start = (min_x * scale_f - 0.5).ceil() as i32;
            let end = (max_x * scale_f - 0.5).floor() as i32 + 1;
            let start = start.max(bounds.x);
            let end = end.min(bounds.right());
            (start < end).then_some((start, end))
        };

        for y in bounds.y..bounds.bottom() {
            let py = (y as f32 + 0.5) * pixel;
            let top_half = py < box_bounds.top + half_h;
            let (left_corner, right_corner) = if top_half { (tl, tr) } else { (bl, br) };
            let from_vertical_edge = if top_half {
                py - box_bounds.top
            } else {
                box_bounds.bottom - py
            };

            // Fast path 1: pure solid interior (including opaque boxes with glow and asymmetric
            // corners such as `lotus`).
            if let Some((colour, alpha, ref table)) = solid_fill {
                if from_vertical_edge >= interior_margin {
                    let left_inset = if from_vertical_edge >= left_corner + interior_margin {
                        interior_margin
                    } else {
                        left_corner + interior_margin
                    };
                    let right_inset = if from_vertical_edge >= right_corner + interior_margin {
                        interior_margin
                    } else {
                        right_corner + interior_margin
                    };
                    if let Some((span_left, span_right)) =
                        span_for(box_bounds.left + left_inset, box_bounds.right - right_inset)
                    {
                        self.measured_span(shaped, y, bounds.x, span_left, pixel);
                        self.paint_presented_span(
                            y,
                            span_left,
                            span_right,
                            colour,
                            alpha,
                            table.as_ref(),
                        );
                        self.measured_span(shaped, y, span_right, bounds.right(), pixel);
                        continue;
                    }
                }
            }

            // Fast path 2: straight top/bottom border and AA rows (constant distance across x).
            if straight_edges {
                let depth = from_vertical_edge.max(0.0);
                let left_inset = left_corner + depth + eps;
                let right_inset = right_corner + depth + eps;
                if let Some((span_left, span_right)) =
                    span_for(box_bounds.left + left_inset, box_bounds.right - right_inset)
                {
                    self.measured_span(shaped, y, bounds.x, span_left, pixel);
                    let sample = shaped.at(Point::new((span_left as f32 + 0.5) * pixel, py), pixel);
                    if sample[3] > 0.0 {
                        let byte = |channel: f32| super::byte(f64::from(channel) * 255.0);
                        let colour = u32::from_be_bytes([
                            u8::MAX,
                            byte(sample[0]),
                            byte(sample[1]),
                            byte(sample[2]),
                        ]);
                        self.paint_presented_span(
                            y,
                            span_left,
                            span_right,
                            colour,
                            f64::from(sample[3]) * strength,
                            None,
                        );
                    }
                    self.measured_span(shaped, y, span_right, bounds.right(), pixel);
                    continue;
                }
            }

            self.measured_span(shaped, y, bounds.x, bounds.right(), pixel);
        }
    }

    /// Stretches straight-RGBA image rows over a box by sampling the source pixel under each buffer
    /// pixel's center.
    /// Pictures are content, so high contrast leaves them unchanged.
    fn stretched(&mut self, area: Area, image: &Image<'_>) {
        let box_ = self.device(rect(area));
        let (width, height) = (image.width as usize, image.height as usize);
        if box_.is_empty() || width == 0 || height == 0 || image.pixels.len() != width * height * 4
        {
            return;
        }
        let visible = box_.intersect(self.clip);
        let strength = self.strength;
        let buffer_key = self.bytes.as_ptr() as usize;
        let (canvas_width, canvas_height, content) = (self.width, self.height, self.content);
        for y in visible.y..visible.bottom() {
            let row = ((i64::from(y - box_.y) * 2 + 1) * height as i64
                / (2 * i64::from(box_.height)))
            .clamp(0, height as i64 - 1) as usize;
            let Some((start_pixel, pixels)) = self.row_unmarked(y, visible.x, visible.right())
            else {
                continue;
            };
            for (index, (drawn, x)) in pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(visible.x..)
                .enumerate()
            {
                let column = ((i64::from(x - box_.x) * 2 + 1) * width as i64
                    / (2 * i64::from(box_.width)))
                .clamp(0, width as i64 - 1) as usize;
                let at = (row * width + column) * 4;
                let [red, green, blue, alpha] = [
                    image.pixels[at],
                    image.pixels[at + 1],
                    image.pixels[at + 2],
                    image.pixels[at + 3],
                ];
                if alpha == 0 {
                    continue;
                }
                let colour = u32::from_be_bytes([0xff, red, green, blue]);
                laid_over(drawn, colour, f64::from(alpha) / 255.0 * strength);
                if !content {
                    super::mark_trusted_pixel(
                        buffer_key,
                        canvas_width,
                        canvas_height,
                        start_pixel + index,
                    );
                }
            }
        }
    }
}

const fn rect(area: Area) -> Rect {
    Rect::new(area.x, area.y, area.width, area.height)
}

thread_local! {
    /// The words a skin sets, in the face its role names: one for each
    /// thread that paints, so its glyphs are rasterized once.
    static WORDS: RefCell<Option<crate::text::Text>> = const { RefCell::new(None) };
}

/// The marks of a window's own buttons, which the shared set does not draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum WindowMark {
    Minimize,
    Maximize,
    Restore,
}

/// How wide a window mark's strokes are, as a share of its square.
const WINDOW_MARK_STROKE: f64 = 0.09;

impl icon::Picture for WindowMark {
    fn sketch(&self, sketch: &mut Sketch) {
        match self {
            Self::Minimize => {
                sketch.stroke(&[(0.25, 0.72), (0.75, 0.72)], WINDOW_MARK_STROKE);
            }
            Self::Maximize => {
                sketch.frame((0.25, 0.25), (0.75, 0.75), WINDOW_MARK_STROKE);
            }
            Self::Restore => {
                sketch.frame((0.36, 0.22), (0.78, 0.64), WINDOW_MARK_STROKE);
                sketch.frame((0.22, 0.36), (0.64, 0.78), WINDOW_MARK_STROKE);
            }
        }
    }
}

impl Painter for Canvas<'_> {
    fn part(&mut self, part: Part) {
        self.part = part;
    }

    fn settle(
        &mut self,
        kind: seeddesk_ui::appearance::skin::Kind,
        area: Area,
        look: &seeddesk_ui::appearance::skin::Look,
        state: seeddesk_ui::appearance::skin::State,
    ) -> seeddesk_ui::appearance::skin::Look {
        crate::motion::settle(kind, area, look, state)
    }

    fn fill(&mut self, area: Area, color: Color) {
        let (colour, alpha) = self.straight(color);
        if alpha <= 0.0 || area.is_empty() {
            return;
        }
        self.as_part(|canvas| {
            let device = canvas.device(rect(area));
            canvas.fill_device_faded(device, colour, alpha);
        });
    }

    fn shaped(&mut self, shaped: &Shaped) {
        if shaped.area.is_empty() {
            return;
        }
        let area = rect(shaped.area);
        if let Some(radius) = Self::drawn_whole(shaped) {
            let (face, alpha) = self.straight(shaped.fill.solid().unwrap_or(Color::TRANSPARENT));
            // A line of no width is still laid down as the canvas always laid
            // an outlined box down, so its rounded corners blend alike.
            match shaped.edge {
                Some(edge) => {
                    let (outline, _) = self.straight(edge.color);
                    let strength = self.strength;
                    self.fill_outlined_faded(
                        area,
                        radius,
                        edge.width as i32,
                        outline,
                        face,
                        strength,
                    );
                }
                None => self.as_part(|canvas| canvas.fill_rounded_faded(area, radius, face, alpha)),
            }
            return;
        }
        if let Some(radius) = Self::drawn_as_tab(shaped) {
            let (face, alpha) = self.straight(shaped.fill.solid().unwrap_or(Color::TRANSPARENT));
            let radius = radius.clamp(0, area.width.min(area.height) / 2);
            self.as_part(|canvas| {
                canvas.clipped(area, |canvas| {
                    canvas.fill_rounded_faded(
                        Rect::new(area.x, area.y, area.width, area.height + radius),
                        radius,
                        face,
                        alpha,
                    );
                });
            });
            return;
        }
        self.as_part(|canvas| {
            if !canvas.content && seeddesk_ui::appearance::high_contrast() {
                canvas.measured(&canvas.contrasted_box(*shaped));
            } else {
                canvas.measured(shaped);
            }
        });
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        let (colour, alpha) = self.straight(color);
        self.as_part(|canvas| {
            canvas.line_faded(
                (f64::from(from.x), f64::from(from.y)),
                (f64::from(to.x), f64::from(to.y)),
                f64::from(width),
                colour,
                alpha,
            );
        });
    }

    fn density(&self) -> f32 {
        self.scale as f32
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        let (colour, alpha) = self.straight(color);
        if alpha <= 0.0 {
            return;
        }
        let scale = self.scale as f32;
        let points: Vec<Point> = points
            .iter()
            .map(|point| Point::new(point.x * scale, point.y * scale))
            .collect();
        let clip = self.clip;
        let within = [clip.x, clip.y, clip.right(), clip.bottom()].map(|side| side as f32);
        let Some([left, top, right, bottom]) = polygon_bounds(&points, within) else {
            return;
        };
        let corners: Vec<(f32, f32)> = points.iter().map(|point| (point.x, point.y)).collect();
        self.with_default_ink(self.part.ink(), |canvas| {
            for y in top..bottom {
                for x in left..right {
                    let at = Point::new(x as f32 + 0.5, y as f32 + 0.5);
                    let covered = coverage(polygon_distance(&corners, at), 1.0);
                    canvas.blend(x, y, colour, f64::from(covered) * alpha);
                }
            }
        });
    }

    fn text(&mut self, area: Area, text: &Text<'_>) {
        let (colour, alpha) = self.straight(text.color);
        if alpha <= 0.0 || area.is_empty() {
            return;
        }
        let align = match text.align {
            Align::Start => crate::text::Align::Start,
            Align::Center => crate::text::Align::Centre,
            Align::End => crate::text::Align::End,
        };
        WORDS.with(|words| {
            let mut words = words.borrow_mut();
            if words.is_none() {
                *words = crate::text::Text::new().ok();
            }
            if let Some(words) = words.as_ref() {
                let ink = crate::text::Ink::faded(colour, alpha);
                let size = text.style.size;
                match text.face {
                    FaceRole::Heading => {
                        words
                            .heading()
                            .draw_in_ink(self, rect(area), align, text.text, size, ink)
                    }
                    FaceRole::Display => {
                        words
                            .display()
                            .draw_in_ink(self, rect(area), align, text.text, size, ink)
                    }
                    // A skin's words are never code, and an app that sets
                    // none should not carry a monospace face for them: a
                    // monospace line is set like a label.
                    FaceRole::Interface | FaceRole::Monospace => {
                        words.draw_in_ink(self, rect(area), align, text.text, size, ink)
                    }
                };
            }
        });
    }

    fn image(&mut self, area: Area, image: &Image<'_>) {
        self.stretched(area, image);
    }

    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        let (colour, alpha) = self.straight(color);
        if alpha <= 0.0 || area.is_empty() {
            return;
        }
        let area = rect(area);
        // The canvas's own tick and dot are the check and dot as designed;
        // a theme that draws the set otherwise gets the set's.
        let as_designed = Style::current().is_as_designed();
        self.as_part(|canvas| match icon {
            Icon::Check if as_designed => canvas.tick_faded(area, colour, alpha),
            Icon::Dot if as_designed => {
                let side = f64::from(area.width.min(area.height));
                canvas.dot_faded(area.middle(), side / 4.0, colour, alpha);
            }
            Icon::Close => icon::draw_faded(canvas, area, &Common::Close, colour, alpha),
            Icon::ArrowLeft => icon::draw_faded(canvas, area, &Common::TriangleLeft, colour, alpha),
            Icon::ArrowRight => {
                icon::draw_faded(canvas, area, &Common::TriangleRight, colour, alpha);
            }
            Icon::ArrowUp => icon::draw_faded(canvas, area, &Common::TriangleUp, colour, alpha),
            Icon::ArrowDown => icon::draw_faded(canvas, area, &Common::TriangleDown, colour, alpha),
            Icon::Minimize => icon::draw_faded(canvas, area, &WindowMark::Minimize, colour, alpha),
            Icon::Maximize => icon::draw_faded(canvas, area, &WindowMark::Maximize, colour, alpha),
            Icon::Restore => icon::draw_faded(canvas, area, &WindowMark::Restore, colour, alpha),
            Icon::Check
            | Icon::Dot
            | Icon::Status(_)
            | Icon::Power
            | Icon::Search
            | Icon::Program(_)
            | Icon::WarningBadge
            | Icon::Patch(_)
            | Icon::Common(_)
            | Icon::Page(_) => icon::draw_member_faded(canvas, area, icon, colour, alpha),
        });
    }
}

#[cfg(test)]
mod tests {
    use seeddesk_ui::appearance::skin::{
        Align, Area, Corner, Corners, Edge, Fill, Glow, Icon, Painter, Part, Point, Shaped, Text,
    };
    use seeddesk_ui::appearance::theme::{Color, FaceRole, TextStyle};
    use seeddesk_ui::appearance::{self, Snapshot};

    use super::super::Canvas;
    use crate::geom::Rect;

    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }

    const GROUND: u32 = 0xff10_1010;
    const SIZE: (i32, i32) = (60, 40);

    fn painted(scale: i32, draw: impl FnOnce(&mut Canvas)) -> Vec<u8> {
        let (width, height) = (SIZE.0 * scale, SIZE.1 * scale);
        let mut bytes = vec![0_u8; usize::try_from(width * height * 4).expect("a small window")];
        let mut canvas = Canvas::new(&mut bytes, width, height, scale);
        canvas.clear(GROUND);
        draw(&mut canvas);
        bytes
    }

    fn at(bytes: &[u8], x: i32, y: i32) -> u32 {
        let index = usize::try_from((y * SIZE.0 + x) * 4).expect("inside the window");
        u32::from_le_bytes(bytes[index..index + 4].try_into().expect("four bytes"))
    }

    fn area() -> Area {
        Area::new(10, 8, 40, 24)
    }

    fn shaped(corners: Corners, fill: Fill) -> Shaped {
        Shaped {
            area: area(),
            corners,
            fill,
            edge: None,
            glow: None,
        }
    }

    const FACE: Color = Color::rgb(40, 80, 160);
    const LINE: Color = Color::rgb(200, 210, 220);

    #[test]
    fn a_box_the_canvas_always_drew_comes_out_exactly_as_it_did() {
        for scale in [1, 2] {
            let outlined = Shaped {
                edge: Some(Edge::new(1.0, LINE)),
                ..shaped(Corners::all(Corner::Round(4.0)), Fill::Solid(FACE))
            };
            assert_eq!(
                painted(scale, |canvas| canvas.shaped(&outlined)),
                painted(scale, |canvas| canvas.fill_outlined(
                    Rect::new(10, 8, 40, 24),
                    4,
                    1,
                    LINE.argb(),
                    FACE.argb()
                ))
            );
            let rounded = shaped(Corners::all(Corner::Round(6.0)), Fill::Solid(FACE));
            assert_eq!(
                painted(scale, |canvas| canvas.shaped(&rounded)),
                painted(scale, |canvas| canvas.fill_rounded(
                    Rect::new(10, 8, 40, 24),
                    6,
                    FACE.argb()
                ))
            );
            let tab = shaped(
                Corners::all(Corner::Round(5.0)).only([true, true, false, false]),
                Fill::Solid(FACE),
            );
            assert_eq!(
                painted(scale, |canvas| canvas.shaped(&tab)),
                painted(scale, |canvas| canvas.fill_tab(
                    Rect::new(10, 8, 40, 24),
                    5,
                    FACE.argb()
                ))
            );
        }
    }

    #[test]
    fn a_measured_outline_keeps_its_ink_even_where_it_meets_the_face() {
        use seeddesk_ui::appearance::Ink;

        let _restore = Restore(appearance::current());
        let mut contrast = Snapshot::default();
        contrast.preferences.high_contrast = true;
        for scale in [1, 2] {
            let cut = Corners::all(Corner::Cut(6.0));
            let mixed = Corners([
                Corner::Cut(7.0),
                Corner::Round(4.5),
                Corner::Square,
                Corner::Scoop(5.0),
            ]);
            for (corners, part, outer, role) in [
                (cut, Part::Ground, None, None),
                (mixed, Part::State, None, None),
                (mixed, Part::Mark, None, Some(Ink::Edge)),
                (cut, Part::Label, Some(Ink::Fill), Some(Ink::Fill)),
            ] {
                let edge = LINE.with_alpha(202);
                let face = FACE.with_alpha(169);
                let sample = |face, edge| Shaped {
                    edge: Some(Edge::new(1.25, edge)),
                    ..shaped(corners, Fill::Solid(face))
                };
                let draw = |canvas: &mut Canvas, sample: Shaped| {
                    canvas.clipped(Rect::new(12, 7, 39, 21), |canvas| {
                        canvas.skin_faded(0.75, |canvas| canvas.shaped(&sample));
                    });
                };
                appearance::adopt(contrast.clone());
                let actual = painted(scale, |canvas| {
                    canvas.part(part);
                    if let Some(ink) = outer {
                        canvas.inked(ink, |canvas| draw(canvas, sample(face, edge)));
                    } else {
                        draw(canvas, sample(face, edge));
                    }
                });
                // Mix already presented, translucent colours at
                // ordinary contrast, including fractional coverage at seams.
                let present = |c: Color, default| {
                    Color::from_argb(appearance::presented_argb(
                        c.argb(),
                        role.unwrap_or(default),
                    ))
                };
                let ground = appearance::presented_argb(GROUND, Ink::Fill);
                let reference = sample(present(face, Ink::Fill), present(edge, Ink::Edge));
                appearance::adopt(Snapshot::default());
                let expected = painted(scale, |canvas| {
                    canvas.clear(ground);
                    draw(canvas, reference);
                });
                assert!(actual == expected, "{part:?} at scale {scale}");
            }
        }
    }

    #[test]
    fn corners_are_cut_or_rounded_one_by_one() {
        let corners = Corners([
            Corner::Cut(8.0),
            Corner::Round(8.0),
            Corner::Square,
            Corner::Round(4.0),
        ]);
        let bytes = painted(1, |canvas| {
            canvas.shaped(&shaped(corners, Fill::Solid(FACE)))
        });
        assert_eq!(at(&bytes, 30, 20), FACE.argb());
        assert_eq!(at(&bytes, 11, 9), GROUND, "the cut takes the top left away");
        assert_eq!(at(&bytes, 13, 14), FACE.argb(), "past the cut is the box");
        assert_eq!(at(&bytes, 48, 9), GROUND, "the top right is rounded off");
        assert_eq!(
            at(&bytes, 49, 31),
            FACE.argb(),
            "the bottom right is square"
        );
        assert_eq!(
            at(&bytes, 10, 31),
            GROUND,
            "the bottom left is rounded a little"
        );
        assert_eq!(at(&bytes, 12, 29), FACE.argb());
        assert_eq!(at(&bytes, 9, 20), GROUND, "nothing outside the box");
    }

    /// A polygon is cut to the clip, keeps to whole pixels inside and is nothing at all where a
    /// corner is at no real place.
    #[test]
    fn a_polygon_stays_in_its_clip_however_far_its_corners_reach() {
        let corners = [(-1e30, -1e30), (1e30, -1e30), (1e30, 1e30), (-1e30, 1e30)];
        let vast = corners.map(|(x, y)| Point::new(x, y));
        let diamond =
            [(30.0, 6.0), (44.0, 20.0), (30.0, 34.0), (16.0, 20.0)].map(|(x, y)| Point::new(x, y));
        for scale in [1, 2] {
            let clipped = |points: &[Point], color| {
                painted(scale, |canvas| {
                    canvas.clipped(Rect::new(10, 8, 20, 12), |canvas| {
                        canvas.polygon(points, color);
                    });
                })
            };
            let filled = painted(scale, |canvas| {
                canvas.fill(Rect::new(10, 8, 20, 12), FACE.argb());
            });
            assert!(clipped(&vast, FACE) == filled, "scale {scale}");
            let empty = painted(scale, |_| {});
            assert!(clipped(&vast, FACE.with_alpha(0)) == empty);
            assert!(clipped(&diamond[..2], FACE) == empty);
            for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut broken = diamond;
                broken[2].y = odd;
                assert!(clipped(&broken, FACE) == empty, "{odd}");
            }
        }
        let bytes = painted(1, |canvas| canvas.polygon(&diamond, FACE));
        assert_eq!(at(&bytes, 30, 20), FACE.argb());
        assert_eq!(at(&bytes, 18, 8), GROUND);
        assert!(![GROUND, FACE.argb()].contains(&at(&bytes, 37, 13)));
    }

    #[test]
    fn a_gradient_runs_from_one_colour_to_the_other_across_its_box() {
        let black = Color::rgb(0, 0, 0);
        let white = Color::rgb(255, 255, 255);
        let linear = Fill::Linear {
            from: [0.0, 0.0],
            to: [1.0, 0.0],
            colors: [black, white],
        };
        let bytes = painted(1, |canvas| canvas.gradient(area(), Corners::SQUARE, linear));
        let red = |x: i32| (at(&bytes, x, 20) >> 16) & 0xff;
        assert!(red(10) < 10, "{:x}", red(10));
        assert!(red(49) > 245, "{:x}", red(49));
        assert!((120..136).contains(&red(30)), "{:x}", red(30));
        assert!(red(20) < red(30) && red(30) < red(40));
        let radial = Fill::Radial {
            center: [0.5, 0.5],
            radius: 0.5,
            colors: [white, black],
        };
        let bytes = painted(1, |canvas| canvas.gradient(area(), Corners::SQUARE, radial));
        assert!((at(&bytes, 30, 20) >> 16) & 0xff > 240);
        assert!((at(&bytes, 10, 20) >> 16) & 0xff < 15);
    }

    #[test]
    fn a_glow_spreads_round_its_box_and_fades() {
        let glow = Glow {
            offset: [0.0, 0.0],
            blur: 6.0,
            spread: 0.0,
            color: Color::rgb(0, 255, 0),
        };
        let bytes = painted(1, |canvas| canvas.glow(area(), Corners::SQUARE, glow));
        let green = |x: i32, y: i32| (at(&bytes, x, y) >> 8) & 0xff;
        assert!(green(30, 7) > green(30, 5), "nearer the edge is stronger");
        assert!(green(30, 5) > 0x10);
        assert_eq!(
            at(&bytes, 30, 20),
            0xff00_ff00,
            "a glow lies under its whole box, which a glow alone leaves open"
        );
        assert_eq!(at(&bytes, 59, 39), GROUND, "far away there is no glow");
    }

    /// An app's canvas cannot see behind itself: a backdrop is its tint.
    #[test]
    fn a_backdrop_is_its_tint() {
        let bytes = painted(1, |canvas| {
            canvas.backdrop(area(), Corners::SQUARE, 12.0, FACE);
        });
        assert_eq!(at(&bytes, 30, 20), FACE.argb());
        assert_eq!(at(&bytes, 5, 5), GROUND);
    }

    /// Verifies skin text uses the theme's role-specific face (heading, numerals) and falls back to
    /// the label's own face when a theme names none (e.g. Original).
    #[test]
    fn a_skin_s_words_are_set_in_the_face_their_role_names() {
        use seeddesk_ui::appearance::theme::{Face, Faces, Published, Theme, ThemeName};
        use seeddesk_ui::appearance::Accent;

        let _restore = Restore(appearance::current());
        let words = |face| {
            painted(1, |canvas| {
                canvas.part(Part::Label);
                canvas.text(
                    Area::new(2, 8, 56, 24),
                    &Text {
                        text: "Mark 42",
                        style: TextStyle::new(13.0, 16),
                        color: LINE,
                        align: Align::Center,
                        face,
                    },
                );
            })
        };
        appearance::adopt(Snapshot::default());
        let label = words(FaceRole::Interface);
        for role in [FaceRole::Heading, FaceRole::Display, FaceRole::Monospace] {
            assert_eq!(
                words(role),
                label,
                "Original sets {role:?} words as a label"
            );
        }

        let mut theme = Theme::original();
        theme.name = "faces".to_owned();
        theme.typography.faces = Faces {
            heading: Face::Orbitron,
            display: Face::SpaceGrotesk,
            monospace: Face::JetbrainsMono,
            ..Faces::ORIGINAL
        };
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("faces").expect("a theme's name");
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot);
        assert_eq!(words(FaceRole::Interface), label);
        let heading = words(FaceRole::Heading);
        let display = words(FaceRole::Display);
        assert_ne!(heading, label, "a title is set in the heading face");
        assert_ne!(display, label, "numerals are set in their own face");
        assert_ne!(heading, display);
        assert_eq!(
            words(FaceRole::Monospace),
            label,
            "a skin's words are never code"
        );
    }

    #[test]
    fn words_marks_and_strokes_land_where_they_are_given() {
        let changed = |bytes: &[u8]| {
            (0..SIZE.1)
                .flat_map(|y| (0..SIZE.0).map(move |x| (x, y)))
                .filter(|&(x, y)| at(bytes, x, y) != GROUND)
                .collect::<Vec<_>>()
        };
        let inside = |points: &[(i32, i32)], area: Area| {
            !points.is_empty()
                && points.iter().all(|&(x, y)| {
                    x >= area.x && x < area.right() && y >= area.y && y < area.bottom()
                })
        };
        let words = painted(1, |canvas| {
            canvas.part(Part::Label);
            canvas.text(
                area(),
                &Text {
                    text: "Mark",
                    style: TextStyle::new(13.0, 16),
                    color: LINE,
                    align: Align::Center,
                    face: FaceRole::Interface,
                },
            );
        });
        assert!(inside(&changed(&words), area()));
        for icon in Icon::all() {
            let mark = Area::new(20, 10, 16, 16);
            let bytes = painted(1, |canvas| canvas.icon(mark, icon, LINE));
            // A stroke's round end may soften the pixel just past its box.
            let reach = Area::new(19, 9, 18, 18);
            assert!(inside(&changed(&bytes), reach), "{icon:?}");
        }
        let stroke = painted(1, |canvas| {
            Painter::stroke(
                canvas,
                Point::new(12.0, 20.0),
                Point::new(48.0, 20.0),
                2.0,
                LINE,
            );
        });
        assert!(inside(&changed(&stroke), Area::new(10, 18, 40, 4)));
        let faded = painted(1, |canvas| {
            canvas.skin_faded(0.5, |canvas| {
                Painter::fill(canvas, area(), Color::rgb(255, 255, 255));
            });
        });
        let level = (at(&faded, 30, 20) >> 16) & 0xff;
        assert!((0x85..0x8a).contains(&level), "{level:x}");
    }

    #[test]
    fn a_picture_is_stretched_over_its_box() {
        let pixels = [255, 0, 0, 255, 0, 0, 255, 255];
        let bytes = painted(1, |canvas| {
            canvas.image(
                area(),
                &seeddesk_ui::appearance::skin::Image {
                    width: 2,
                    height: 1,
                    pixels: &pixels,
                },
            );
        });
        assert_eq!(at(&bytes, 12, 20), 0xffff_0000);
        assert_eq!(at(&bytes, 48, 20), 0xff00_00ff);
        assert_eq!(at(&bytes, 5, 20), GROUND);
    }

    #[test]
    fn measured_fast_path_matches_per_pixel_reference() {
        fn reference_measured(
            scale: i32,
            clip: Option<Rect>,
            strength: f64,
            shape: &Shaped,
        ) -> Vec<u8> {
            painted(scale, |canvas| {
                let draw = |canvas: &mut Canvas| {
                    let pixel = 1.0 / scale as f32;
                    let reach = shape.reach(pixel);
                    let dev = |v: f32, up: bool| {
                        let scaled = f64::from(v) * f64::from(scale);
                        if up {
                            super::super::ceil(scaled)
                        } else {
                            super::super::floor(scaled)
                        }
                    };
                    let left = dev(reach.left, false);
                    let top = dev(reach.top, false);
                    let bounds = Rect::new(
                        left,
                        top,
                        dev(reach.right, true) - left,
                        dev(reach.bottom, true) - top,
                    )
                    .intersect(canvas.clip);
                    for y in bounds.y..bounds.bottom() {
                        let py = (y as f32 + 0.5) * pixel;
                        for x in bounds.x..bounds.right() {
                            let px = (x as f32 + 0.5) * pixel;
                            let colour = shape.at(Point::new(px, py), pixel);
                            let alpha = f64::from(colour[3]) * strength;
                            if alpha > 0.0 {
                                let byte =
                                    |channel: f32| super::super::byte(f64::from(channel) * 255.0);
                                let argb = u32::from_be_bytes([
                                    u8::MAX,
                                    byte(colour[0]),
                                    byte(colour[1]),
                                    byte(colour[2]),
                                ]);
                                canvas.blend_presented(x, y, argb, alpha);
                            }
                        }
                    }
                };
                if let Some(clip) = clip {
                    canvas.clipped(clip, draw);
                } else {
                    draw(canvas);
                }
            })
        }

        let lotus = Corners([
            Corner::Round(10.0),
            Corner::Square,
            Corner::Round(10.0),
            Corner::Square,
        ]);
        let mixed = Corners([
            Corner::Cut(7.0),
            Corner::Round(5.5),
            Corner::Scoop(6.0),
            Corner::Square,
        ]);
        let scoop = Corners::all(Corner::Scoop(6.0));
        let glow = Glow {
            offset: [1.0, 2.0],
            blur: 5.0,
            spread: 2.0,
            color: Color::rgba(220, 140, 40, 160),
        };
        let cases = [
            (
                "lotus_opaque_outlined",
                Shaped {
                    edge: Some(Edge::new(1.0, LINE)),
                    ..shaped(lotus, Fill::Solid(FACE))
                },
            ),
            (
                "lotus_translucent_outlined",
                Shaped {
                    edge: Some(Edge::new(1.5, LINE.with_alpha(190))),
                    ..shaped(lotus, Fill::Solid(FACE.with_alpha(170)))
                },
            ),
            (
                "lotus_opaque_with_glow",
                Shaped {
                    edge: Some(Edge::new(1.0, LINE)),
                    glow: Some(glow),
                    ..shaped(lotus, Fill::Solid(FACE))
                },
            ),
            (
                "lotus_translucent_with_glow",
                Shaped {
                    edge: Some(Edge::new(1.0, LINE)),
                    glow: Some(glow),
                    ..shaped(lotus, Fill::Solid(FACE.with_alpha(140)))
                },
            ),
            (
                "mixed_corners_outlined",
                Shaped {
                    edge: Some(Edge::new(1.25, LINE)),
                    ..shaped(mixed, Fill::Solid(FACE))
                },
            ),
            (
                "scoop_no_edge",
                shaped(scoop, Fill::Solid(FACE.with_alpha(210))),
            ),
            (
                "lotus_gradient",
                Shaped {
                    edge: Some(Edge::new(1.0, LINE)),
                    ..shaped(
                        lotus,
                        Fill::Linear {
                            from: [0.0, 0.0],
                            to: [1.0, 1.0],
                            colors: [FACE, LINE],
                        },
                    )
                },
            ),
        ];

        for scale in [1, 2, 3] {
            for (name, case) in &cases {
                for (clip, strength) in [
                    (None, 1.0),
                    (Some(Rect::new(13, 10, 31, 17)), 1.0),
                    (None, 0.65),
                ] {
                    let actual = painted(scale, |canvas| {
                        let draw = |canvas: &mut Canvas| {
                            canvas.skin_faded(strength, |canvas| canvas.measured(case));
                        };
                        if let Some(clip) = clip {
                            canvas.clipped(clip, draw);
                        } else {
                            draw(canvas);
                        }
                    });
                    let expected = reference_measured(scale, clip, strength, case);
                    assert_eq!(
                        actual, expected,
                        "mismatch for {name} scale={scale} clip={clip:?} strength={strength}"
                    );
                }
            }
        }
    }
}
