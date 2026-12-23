//! CanvasPainter adapter routing skin ops through the window's CPU/planning/repaint/GPU pipeline.
//! Original boxes keep exact legacy geometry (inset face inside edge plate); color opacity is
//! ignored on opaque UI roles and honored only for explicitly translucent skin fills/marks.

use super::shaped::draw_shaped;
use super::{
    blend_faded_shape, call, circle_distance, fill_rect, fit_text_prefix, gpu_scene,
    outline_distance, rounded_rect_clipped, segment_distance, shade_rect, text_width,
    triangle_distance, Area as CanvasArea, Canvas, CanvasWork, Color, DeviceRect, Font, Signature,
};
use seeddesk_ui::appearance::icon_set::{self, Design, Softening, Style as IconStyle};
use seeddesk_ui::appearance::skin::geometry::{polygon_bounds, polygon_distance};
use seeddesk_ui::appearance::skin::{
    Align, Area, Corners, Icon, Image, Painter, Part, Point, Shaped, Text,
};
use seeddesk_ui::appearance::theme::Color as ThemeColor;
use seeddesk_ui::appearance::Ink;
use std::cell::OnceCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

/// The side of the glyph drawn inside one window control, and of every
/// window mark the painter draws ([`Icon::Close`] and its kin).
pub const WINDOW_CONTROL_GLYPH: f32 = 9.0;
pub const WINDOW_CONTROL_STROKE: f32 = 1.25;
const WINDOW_CONTROL_RESTORE_OFFSET: f32 = 2.5;

pub struct CanvasPainter<'p, 'c> {
    canvas: &'p mut Canvas<'c>,
    /// The face a skin's words are set in. A painter made without one sets
    /// none: the standard skins set no words, and a control whose skin may is
    /// drawn with the window's font.
    font: Option<&'p Font>,
    part: Part,
    /// The rows a control in a scrolling band is cut to, from the first up
    /// to but not including the second, in logical pixels.
    rows: (i32, i32),
}

impl<'p, 'c> CanvasPainter<'p, 'c> {
    pub fn new(canvas: &'p mut Canvas<'c>) -> Self {
        Self {
            canvas,
            font: None,
            part: Part::Ground,
            rows: (i32::MIN, i32::MAX),
        }
    }

    #[must_use]
    pub fn with_font(self, font: &'p Font) -> Self {
        Self {
            font: Some(font),
            ..self
        }
    }

    #[must_use]
    pub fn with_rows(self, top: i32, bottom: i32) -> Self {
        Self {
            rows: (top, bottom),
            ..self
        }
    }

    /// Draws `draw` in the ink high contrast gives the part being drawn,
    /// unless the drawing around the control already said what it draws, as
    /// every one of the window's own drawing calls defers to it.
    fn inked(&mut self, draw: impl FnOnce(&mut Canvas<'c>, (i32, i32))) {
        let (ink, rows) = (self.part.ink(), self.rows);
        self.canvas
            .with_default_ink(ink, |canvas| draw(canvas, rows));
    }
}

fn canvas_area(area: Area) -> CanvasArea {
    CanvasArea {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    }
}

fn split(color: ThemeColor) -> (Color, u8) {
    (Color::from_theme(color), color.alpha())
}

fn within_rows(area: Area, (top, bottom): (i32, i32)) -> Area {
    let first = area.y.max(top);
    let last = area.bottom().min(bottom);
    Area {
        y: first,
        height: last.saturating_sub(first).max(0),
        ..area
    }
}

fn lay_rounded(canvas: &mut Canvas<'_>, area: Area, radius: i32, color: Color, rows: (i32, i32)) {
    if area.is_empty() {
        return;
    }
    if radius <= 0 && rows == (i32::MIN, i32::MAX) {
        fill_rect(canvas, area.x, area.y, area.width, area.height, color);
    } else {
        rounded_rect_clipped(
            canvas,
            area.x,
            area.y,
            area.width,
            area.height,
            radius.max(0),
            color,
            rows.0,
            rows.1,
        );
    }
}

/// The one whole-pixel radius a box is rounded by at every corner, when the
/// window's rounded rectangles can lay it down exactly as a theme wrote it.
fn whole_radius(shaped: &Shaped) -> Option<i32> {
    let radius = shaped.uniform_radius()?;
    (radius.fract() == 0.0).then_some(radius as i32)
}

impl Painter for CanvasPainter<'_, '_> {
    fn settle(
        &mut self,
        kind: seeddesk_ui::appearance::skin::Kind,
        area: Area,
        look: &seeddesk_ui::appearance::skin::Look,
        state: seeddesk_ui::appearance::skin::State,
    ) -> seeddesk_ui::appearance::skin::Look {
        crate::skins::motion::settle(kind, area, look, state)
    }

    fn part(&mut self, part: Part) {
        self.part = part;
    }

    fn fill(&mut self, area: Area, color: ThemeColor) {
        let (color, opacity) = split(color);
        if opacity == 0 || area.is_empty() {
            return;
        }
        // Matches legacy fill_rect high-contrast inking: boxes <= 2px thick are treated as lines
        // unless an outer ink context overrides it.
        let ink = Ink::of_box(i64::from(area.width), i64::from(area.height), 2);
        let rows = self.rows;
        self.canvas.with_default_ink(ink, |canvas| {
            if opacity == u8::MAX {
                lay_rounded(canvas, area, 0, color, rows);
            } else {
                let cut = within_rows(area, rows);
                if !cut.is_empty() {
                    shade_rect(canvas, cut.x, cut.y, cut.width, cut.height, color, opacity);
                }
            }
        });
    }

    fn shaped(&mut self, shaped: &Shaped) {
        if shaped.area.is_empty() && shaped.glow.is_none() {
            return;
        }
        let face = shaped.fill.solid().map(split);
        let edge = shaped.edge.filter(|edge| edge.width > 0.0);
        let lowered = whole_radius(shaped).and_then(|radius| match (face, edge) {
            (Some((_, 0)), None) => Some((radius, None, None)),
            (Some((face, u8::MAX)), None) => Some((radius, Some(face), None)),
            (Some((face, u8::MAX)), Some(edge))
                if edge.width.fract() == 0.0 && edge.color.alpha() == u8::MAX =>
            {
                Some((
                    radius,
                    Some(face),
                    Some((edge.width as i32, Color::from_theme(edge.color))),
                ))
            }
            _ => None,
        });
        self.inked(|canvas, rows| match lowered {
            Some((radius, face, edge)) => {
                let mut inner = (shaped.area, radius);
                if let Some((width, color)) = edge {
                    lay_rounded(canvas, shaped.area, radius, color, rows);
                    inner = (shaped.area.inset(width), radius - width);
                }
                if let Some(face) = face {
                    lay_rounded(canvas, inner.0, inner.1, face, rows);
                }
            }
            None => draw_shaped(canvas, shaped, rows.0, rows.1),
        });
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: ThemeColor) {
        let (color, opacity) = split(color);
        if ![from.x, from.y, to.x, to.y, width]
            .iter()
            .all(|value| value.is_finite())
        {
            return;
        }
        let half = width.max(0.0) / 2.0;
        let reach = (half.ceil() as i32).saturating_add(1);
        let around = |length: f32| {
            (length.abs().ceil() as i32)
                .saturating_add(reach.saturating_mul(2))
                .saturating_add(1)
        };
        let area = CanvasArea {
            x: (from.x.min(to.x).floor() as i32).saturating_sub(reach),
            y: (from.y.min(to.y).floor() as i32).saturating_sub(reach),
            width: around(from.x - to.x),
            height: around(from.y - to.y),
        };
        let (start, end) = ((from.x, from.y), (to.x, to.y));
        self.inked(|canvas, rows| {
            blend_faded_shape(
                canvas,
                area,
                rows,
                color,
                opacity,
                &[from.x, from.y, to.x, to.y, half],
                |x, y| segment_distance(x, y, start, end, half),
            );
        });
    }

    fn density(&self) -> f32 {
        self.canvas.scale
    }

    fn polygon(&mut self, points: &[Point], color: ThemeColor) {
        let (color, opacity) = split(color);
        // The whole window in logical pixels, whichever part of it this pass repaints.
        let scale = self.canvas.scale.max(f32::MIN_POSITIVE);
        let origin = self.canvas.origin_y;
        let window = [
            0,
            0_i32.saturating_sub(origin),
            self.canvas.device_width,
            self.canvas.device_height.saturating_sub(origin),
        ]
        .map(|side| side as f32 / scale);
        let Some([x, y, right, bottom]) = polygon_bounds(points, window) else {
            return;
        };
        let area = CanvasArea {
            x,
            y,
            width: right - x,
            height: bottom - y,
        };
        let shape: Vec<f32> = points.iter().flat_map(|point| [point.x, point.y]).collect();
        let corners: Vec<(f32, f32)> = points.iter().map(|point| (point.x, point.y)).collect();
        self.inked(|canvas, rows| {
            blend_faded_shape(canvas, area, rows, color, opacity, &shape, |x, y| {
                polygon_distance(&corners, Point::new(x, y))
            });
        });
    }

    fn text(&mut self, area: Area, text: &Text<'_>) {
        let Some(font) = self.font.map(|font| font.in_role(text.face)) else {
            return;
        };
        let size = text.style.size;
        let shown = fit_text_prefix(font, text.text, area.width, size);
        if shown.is_empty() {
            return;
        }
        let width = text_width(font, &shown, size).round() as i32;
        let x = match text.align {
            Align::Start => area.x,
            Align::Center => area.x + (area.width - width) / 2,
            Align::End => area.right() - width,
        };
        let line = font.line_metrics(size);
        let top = area.y + (area.height - text.style.line_height) / 2;
        let leading = (text.style.line_height as f32 - line.0 - line.1) / 2.0;
        let baseline = top + (leading + line.0).round() as i32;
        let color = Color::from_theme(text.color);
        let rows = self.rows;
        self.canvas.inked(Part::Label.ink(), |canvas| {
            super::draw_text_clipped(
                canvas, font, x, baseline, &shown, size, color, rows.0, rows.1,
            );
        });
    }

    fn image(&mut self, area: Area, image: &Image<'_>) {
        let rows = self.rows;
        draw_image(self.canvas, area, image, rows);
    }

    fn icon(&mut self, area: Area, icon: Icon, color: ThemeColor) {
        let (color, opacity) = split(color);
        if opacity == 0 || area.is_empty() {
            return;
        }
        self.inked(|canvas, rows| draw_icon(canvas, area, icon, color, opacity, rows));
    }

    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: ThemeColor) {
        // The window cannot see what lies behind it, and neither canvas blurs
        // cheaply what it has drawn itself, so frosted glass is its tint.
        let _ = blur;
        self.shaped(&Shaped {
            corners,
            ..Shaped::plain(area, tint)
        });
    }
}

/// Uses legacy hardcoded marks (window controls, tick, dot, triangles) when the theme uses the icon
/// set as designed (e.g., Original); otherwise delegates to draw_member.
fn draw_icon(
    canvas: &mut Canvas<'_>,
    area: Area,
    icon: Icon,
    color: Color,
    opacity: u8,
    rows: (i32, i32),
) {
    let center_x = area.x as f32 + area.width as f32 / 2.0;
    let center_y = area.y as f32 + area.height as f32 / 2.0;
    let bounds = canvas_area(area);
    let as_designed = IconStyle::current().is_as_designed();
    match icon {
        Icon::Close | Icon::Minimize | Icon::Maximize | Icon::Restore if as_designed => {
            draw_window_mark(canvas, bounds, icon, color, opacity, rows);
        }
        Icon::Check if as_designed => {
            let (x, y, size) = (area.x as f32, area.y as f32, area.width as f32);
            let first = (x + size * 0.24, y + size * 0.52);
            let corner = (x + size * 0.43, y + size * 0.72);
            let last = (x + size * 0.78, y + size * 0.30);
            blend_faded_shape(
                canvas,
                bounds,
                rows,
                color,
                opacity,
                &[x, y, size],
                |px, py| {
                    segment_distance(px, py, first, corner, 1.0)
                        .min(segment_distance(px, py, corner, last, 1.0))
                },
            );
        }
        Icon::Dot if as_designed => {
            let radius = (area.width.min(area.height) as f32 / 2.0 - 1.0).max(0.0);
            blend_faded_shape(
                canvas,
                bounds,
                rows,
                color,
                opacity,
                &[center_x, center_y, radius],
                |px, py| circle_distance(px, py, center_x, center_y, radius),
            );
        }
        Icon::ArrowLeft | Icon::ArrowRight | Icon::ArrowUp | Icon::ArrowDown if as_designed => {
            let half = seeddesk_ui::appearance::metric(4) as f32;
            let corners = match icon {
                Icon::ArrowRight => [
                    (center_x - half / 2.0, center_y - half),
                    (center_x - half / 2.0, center_y + half),
                    (center_x + half, center_y),
                ],
                Icon::ArrowLeft => [
                    (center_x + half / 2.0, center_y - half),
                    (center_x + half / 2.0, center_y + half),
                    (center_x - half, center_y),
                ],
                Icon::ArrowDown => [
                    (center_x - half, center_y - half / 2.0),
                    (center_x + half, center_y - half / 2.0),
                    (center_x, center_y + half),
                ],
                _ => [
                    (center_x - half, center_y + half / 2.0),
                    (center_x + half, center_y + half / 2.0),
                    (center_x, center_y - half),
                ],
            };
            let turn = match icon {
                Icon::ArrowRight => 0.0,
                Icon::ArrowDown => 1.0,
                Icon::ArrowLeft => 2.0,
                _ => 3.0,
            };
            blend_faded_shape(
                canvas,
                bounds,
                rows,
                color,
                opacity,
                &[center_x, center_y, half, turn],
                |px, py| triangle_distance(px, py, corners),
            );
        }
        _ => draw_member(canvas, area, icon, color, opacity, rows),
    }
}

/// Draws an icon-set member centered in area: shell-authored icons at authored logical size
/// (clamped to fit), sketched icons sized to the centered square.
fn draw_member(
    canvas: &mut Canvas<'_>,
    area: Area,
    icon: Icon,
    color: Color,
    opacity: u8,
    rows: (i32, i32),
) {
    let style = IconStyle::current();
    let design = icon.design(&style);
    let fits = area.width.min(area.height) as f32;
    let side = match &design {
        Design::Ink { half, .. } => (half.0.max(half.1) * 2.0).min(fits),
        Design::Sketch(_) => fits,
    };
    let scale = canvas.scale.max(f32::MIN_POSITIVE);
    let across = (side * scale).round() as i32;
    if across <= 0 {
        return;
    }
    let center_x = area.x as f32 + area.width as f32 / 2.0;
    let center_y = area.y as f32 + area.height as f32 / 2.0;
    let left = (center_x * scale).round() as i32 - across / 2;
    let top = (center_y * scale).round() as i32 - across / 2;
    let logical = |device: i32| device as f32 / scale;
    let (first_x, first_y) = (logical(left).floor() as i32, logical(top).floor() as i32);
    let bounds = CanvasArea {
        x: first_x,
        y: first_y,
        width: logical(left + across).ceil() as i32 - first_x,
        height: logical(top + across).ceil() as i32 - first_y,
    };
    // The mark and the style are told to the frame by a digest, whole
    // numbers a single-precision float holds exactly.
    let mut digest = DefaultHasher::new();
    (icon, style).hash(&mut digest);
    let digest = digest.finish();
    let pieces = [digest & 0xff_ffff, (digest >> 24) & 0xff_ffff, digest >> 48].map(|piece| {
        // Each piece is under 2^24.
        piece as f32
    });
    // The mask is rasterized only once the frame needs the mark's pixels.
    let mask = OnceCell::new();
    blend_faded_shape(
        canvas,
        bounds,
        rows,
        color,
        opacity,
        &[
            pieces[0],
            pieces[1],
            pieces[2],
            left as f32,
            top as f32,
            across as f32,
        ],
        |x, y| {
            let mask = mask.get_or_init(|| icon_set::mask(&design, across, Softening::Distance));
            let (column, row) = (
                (x * scale).floor() as i32 - left,
                (y * scale).floor() as i32 - top,
            );
            let covered = if (0..across).contains(&column) && (0..across).contains(&row) {
                mask[(row * across + column) as usize]
            } else {
                0
            };
            // The distance whose blend is exactly the mask's coverage.
            (0.5 - f32::from(covered) / 255.0) / scale
        },
    );
}

fn draw_window_mark(
    canvas: &mut Canvas<'_>,
    area: CanvasArea,
    icon: Icon,
    color: Color,
    opacity: u8,
    rows: (i32, i32),
) {
    let center_x = area.x as f32 + area.width as f32 / 2.0;
    let center_y = area.y as f32 + area.height as f32 / 2.0;
    let half = WINDOW_CONTROL_GLYPH / 2.0;
    let glyph = |x: f32, y: f32| -> f32 {
        match icon {
            Icon::Minimize => segment_distance(
                x,
                y,
                (center_x - half, center_y + half),
                (center_x + half, center_y + half),
                WINDOW_CONTROL_STROKE,
            ),
            Icon::Restore => {
                let offset = WINDOW_CONTROL_RESTORE_OFFSET;
                outline_distance(
                    x,
                    y,
                    center_x + offset / 2.0,
                    center_y - offset / 2.0,
                    half - offset / 2.0,
                    WINDOW_CONTROL_STROKE,
                )
                .min(outline_distance(
                    x,
                    y,
                    center_x - offset / 2.0,
                    center_y + offset / 2.0,
                    half - offset / 2.0,
                    WINDOW_CONTROL_STROKE,
                ))
            }
            Icon::Maximize => {
                outline_distance(x, y, center_x, center_y, half, WINDOW_CONTROL_STROKE)
            }
            _ => segment_distance(
                x,
                y,
                (center_x - half, center_y - half),
                (center_x + half, center_y + half),
                WINDOW_CONTROL_STROKE,
            )
            .min(segment_distance(
                x,
                y,
                (center_x - half, center_y + half),
                (center_x + half, center_y - half),
                WINDOW_CONTROL_STROKE,
            )),
        }
    };
    let (kind, restore) = match icon {
        Icon::Minimize => (0.0, 0.0),
        Icon::Maximize => (1.0, 0.0),
        Icon::Restore => (1.0, 1.0),
        _ => (2.0, 0.0),
    };
    blend_faded_shape(
        canvas,
        area,
        rows,
        color,
        opacity,
        &[kind, restore, center_x, center_y, half],
        glyph,
    );
}

/// A picture stretched over `area`, each device pixel taking the picture's
/// pixel under its centre, blended by the picture's own opacity. High
/// contrast moves the colours an interface paints with, never a picture's.
fn draw_image(canvas: &mut Canvas<'_>, area: Area, image: &Image<'_>, rows: (i32, i32)) {
    let (left, top) = (canvas.device(area.x), canvas.device(area.y));
    let (right, bottom) = (canvas.device(area.right()), canvas.device(area.bottom()));
    let (width, height) = (right - left, bottom - top);
    if width <= 0
        || height <= 0
        || image.width == 0
        || image.height == 0
        || image.pixels.len() != image.width as usize * image.height as usize * 4
    {
        return;
    }
    let (row_top, row_bottom) = (canvas.device(rows.0), canvas.device(rows.1));
    let bounds = DeviceRect::new(left, top.max(row_top), right, bottom.min(row_bottom));
    let signature = Signature::of(call::THUMBNAIL)
        .area(canvas_area(area))
        .u32(image.width)
        .u32(image.height)
        .i32(row_top)
        .i32(row_bottom)
        .bytes(image.pixels);
    if canvas.skip(bounds, signature.value()) {
        return;
    }
    if matches!(canvas.work, CanvasWork::Gpu(_)) {
        let picture = Arc::new(gpu_scene::Image {
            width: image.width,
            height: image.height,
            rgba: Arc::from(image.pixels),
        });
        let clip = DeviceRect::new(0, row_top, canvas.device_width, row_bottom);
        canvas.gpu_image(
            DeviceRect::new(left, top, right, bottom),
            clip,
            picture,
            // White leaves a picture's own colours as they are.
            Color(255, 255, 255), // theme-ratchet: content
        );
        return;
    }
    let bounds = bounds.clamped(canvas.bounds());
    for y in bounds.top..bounds.bottom {
        let v = ((i64::from(y - top) * 2 + 1) * i64::from(image.height) / (2 * i64::from(height)))
            .clamp(0, i64::from(image.height) - 1) as usize;
        for x in bounds.left..bounds.right {
            let u = ((i64::from(x - left) * 2 + 1) * i64::from(image.width)
                / (2 * i64::from(width)))
            .clamp(0, i64::from(image.width) - 1) as usize;
            let at = (v * image.width as usize + u) * 4;
            let pixel = &image.pixels[at..at + 4];
            if pixel[3] == 0 || !canvas.paints(x, y) {
                continue;
            }
            super::blend_picture_pixel(canvas, x, y, Color(pixel[0], pixel[1], pixel[2]), pixel[3]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rounded_rect;
    use seeddesk_ui::appearance::skin::{
        self, Corner, Family, Fill, Glow, Look, Op, Recording, State,
    };
    use seeddesk_ui::appearance::theme::Theme;

    const GROUND: [u8; 4] = [9, 18, 27, 255];

    fn drawn(width: i32, height: i32, scale: f32, draw: impl FnOnce(&mut Canvas<'_>)) -> Vec<u8> {
        let (device_width, device_height) = (
            (width as f32 * scale).round() as i32,
            (height as f32 * scale).round() as i32,
        );
        let mut pixels = GROUND.repeat(device_width as usize * device_height as usize);
        draw(&mut Canvas::over(
            &mut pixels,
            device_width,
            device_height,
            scale,
        ));
        pixels
    }

    fn at(pixels: &[u8], device_width: usize, x: usize, y: usize) -> [u8; 3] {
        let index = (y * device_width + x) * 4;
        [pixels[index + 2], pixels[index + 1], pixels[index]]
    }

    fn theme_color(color: Color) -> ThemeColor {
        ThemeColor::rgb(color.0, color.1, color.2)
    }

    fn replay(painter: &mut dyn Painter, recording: &Recording) {
        for op in &recording.ops {
            match op {
                Op::Fill(part, area, color) => {
                    painter.part(*part);
                    painter.fill(*area, *color);
                }
                Op::Shaped(part, shaped) => {
                    painter.part(*part);
                    painter.shaped(shaped);
                }
                Op::Stroke(part, from, to, width, color) => {
                    painter.part(*part);
                    painter.stroke(*from, *to, *width, *color);
                }
                Op::Polygon(part, points, color) => {
                    painter.part(*part);
                    painter.polygon(points, *color);
                }
                Op::Icon(part, area, icon, color) => {
                    painter.part(*part);
                    painter.icon(*area, *icon, *color);
                }
                Op::Backdrop(part, area, corners, blur, tint) => {
                    painter.part(*part);
                    painter.backdrop(*area, *corners, *blur, *tint);
                }
                Op::Text(..) | Op::Image(..) => panic!("this test asks for no words or pictures"),
            }
        }
    }

    #[test]
    fn a_plain_box_is_laid_down_exactly_as_the_window_drew_it() {
        let (edge, face) = (Color(62, 66, 82), Color(31, 34, 43));
        let area = Area::new(10, 7, 63, 29);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for (radius, width) in [(9, 1), (16, 2), (0, 1), (3, 0)] {
                let look =
                    Look::new(Family::Mutator)
                        .rest(theme_color(face))
                        .corners(skin::Corners::all(if radius > 0 {
                            Corner::Round(radius as f32)
                        } else {
                            Corner::Square
                        }));
                let look = if width > 0 {
                    look.edge(width, theme_color(edge))
                } else {
                    look
                };
                for rows in [(i32::MIN, i32::MAX), (12, 30)] {
                    let skinned = drawn(90, 50, scale, |canvas| {
                        skin::card(
                            &mut CanvasPainter::new(canvas).with_rows(rows.0, rows.1),
                            &Theme::original(),
                            area,
                            &look,
                            State::REST,
                        );
                    });
                    let original = drawn(90, 50, scale, |canvas| {
                        let (x, y, w, h) = (area.x, area.y, area.width, area.height);
                        let (top, bottom) = rows;
                        if width > 0 {
                            rounded_rect_clipped(canvas, x, y, w, h, radius, edge, top, bottom);
                        }
                        rounded_rect_clipped(
                            canvas,
                            x + width,
                            y + width,
                            w - 2 * width,
                            h - 2 * width,
                            radius - width,
                            face,
                            top,
                            bottom,
                        );
                    });
                    assert!(
                        skinned == original,
                        "radius {radius}, edge {width}, scale {scale}, rows {rows:?}"
                    );
                }
            }
        }
        let skinned = drawn(40, 40, 1.5, |canvas| {
            CanvasPainter::new(canvas)
                .shaped(&Shaped::plain(Area::new(3, 4, 20, 11), theme_color(face)));
        });
        let original = drawn(40, 40, 1.5, |canvas| {
            fill_rect(canvas, 3, 4, 20, 11, face);
        });
        assert!(skinned == original);
        let rounded = drawn(40, 40, 1.0, |canvas| {
            rounded_rect(canvas, 3, 4, 20, 11, 4, face);
        });
        assert!(rounded != original, "the comparison sees a corner");
    }

    #[test]
    fn a_recorded_skin_with_cut_corners_an_edge_and_a_glow_draws_what_it_recorded() {
        let face = ThemeColor::rgb(200, 60, 40);
        let edge = ThemeColor::rgb(250, 240, 80);
        let look = Look::new(Family::Mutator)
            .rest(face)
            .edge(2, edge)
            .corners(skin::Corners([
                Corner::Cut(12.0),
                Corner::Round(12.0),
                Corner::Square,
                Corner::Round(0.0),
            ]))
            .glow(Some(Glow {
                offset: [0.0, 4.0],
                blur: 8.0,
                spread: 0.0,
                color: ThemeColor::rgba(0, 200, 255, 255),
            }));
        let area = Area::new(20, 20, 60, 40);
        let mut recording = Recording::new();
        skin::card(&mut recording, &Theme::original(), area, &look, State::REST);
        let [Op::Shaped(_, shaped)] = recording.ops.as_slice() else {
            panic!("a card is one shaped box: {:?}", recording.ops);
        };
        assert!(!shaped.is_plain());
        for scale in [1.0, 2.0] {
            let pixels = drawn(100, 90, scale, |canvas| {
                replay(&mut CanvasPainter::new(canvas), &recording);
            });
            let width = (100.0 * scale) as usize;
            let device = |x: f32, y: f32| ((x * scale) as usize, (y * scale) as usize);
            let pixel = |x: f32, y: f32| {
                let (x, y) = device(x, y);
                at(&pixels, width, x, y)
            };
            assert_eq!(pixel(50.0, 40.0), [200, 60, 40], "the face");
            assert_eq!(pixel(50.0, 20.5), [250, 240, 80], "the edge along the top");
            assert_eq!(
                pixel(78.5, 59.5),
                [250, 240, 80],
                "the square corner's edge"
            );
            // The cut corner's tip is outside the box: neither its face nor
            // its edge, only the ground and the faint top of a shadow that
            // falls downward.
            let tip = pixel(21.0, 21.0);
            assert!(
                tip.iter()
                    .zip([GROUND[2], GROUND[1], GROUND[0]])
                    .all(|(drawn, ground)| drawn.abs_diff(ground) <= 8),
                "the cut corner's tip: {tip:?}"
            );
            // The round corner beside it keeps what the cut takes away.
            assert_eq!(pixel(23.5, 40.0), [200, 60, 40]);
            let below = pixel(50.0, 63.0);
            let further = pixel(50.0, 70.0);
            let above = pixel(50.0, 17.0);
            assert!(below[2] > further[2] && further[2] >= GROUND[0]);
            assert!(below[2] > above[2], "{below:?} {above:?}");
            assert_eq!(pixel(50.0, 88.0), [GROUND[2], GROUND[1], GROUND[0]]);
        }
        let mut scene = gpu_scene::Scene::default();
        replay(
            &mut CanvasPainter::new(&mut Canvas::gpu(100, 90, 1.0, &mut scene)),
            &recording,
        );
        assert!(
            scene
                .commands
                .iter()
                .any(|command| matches!(command, gpu_scene::Command::Shape(_))),
            "the graphics card draws it by its own shape"
        );
    }

    #[test]
    fn a_gradient_runs_from_its_first_colour_to_its_second() {
        let pixels = drawn(100, 20, 1.0, |canvas| {
            CanvasPainter::new(canvas).gradient(
                Area::new(0, 0, 100, 20),
                skin::Corners::all(Corner::Round(4.0)),
                Fill::Linear {
                    from: [0.0, 0.0],
                    to: [1.0, 0.0],
                    colors: [ThemeColor::rgb(0, 0, 0), ThemeColor::rgb(250, 0, 200)],
                },
            );
        });
        let left = at(&pixels, 100, 5, 10);
        let middle = at(&pixels, 100, 50, 10);
        let right = at(&pixels, 100, 95, 10);
        assert!(left[0] < 20 && right[0] > 230, "{left:?} {right:?}");
        assert!((i32::from(middle[0]) - 125).abs() <= 3, "{middle:?}");
        assert_eq!(middle[1], 0);
    }

    fn theme_with_recipes(name: &str, recipes: &str) -> Theme {
        let file = seeddesk_ui::appearance::theme::SHIPPED[0].file;
        let anchor = "\"name\": \"original\",";
        assert!(
            file.contains(anchor),
            "Original's theme file must carry its name"
        );
        let written = file.replacen(
            anchor,
            &format!("\"name\": {name:?},\n  \"skin_recipes\": {{ {recipes} }},"),
            1,
        );
        Theme::parse(&written).expect("a drawable theme")
    }

    /// A theme's recipe reaches the window through the same painter: square fills, faceted boxes,
    /// glows, strokes and polygons, at every scale and inside the rows a control is cut to.
    #[test]
    fn a_recipe_is_drawn_by_the_window_s_own_painter() {
        let ops = r##"{ "ops": [
            { "draw": { "box": {
                "corners": { "form": "cut", "size": { "share": 0.25 } },
                "fill": { "linear": { "from": [0.0, 0.0], "to": [0.0, 1.0],
                    "colors": ["face", { "mix": ["face", "accent", 0.5] }] } },
                "glow": { "blur": 4.0, "color": { "with_alpha": ["accent", 0.5] } } } } },
            { "when": [{ "hovered": true }], "draw": { "line": { "width": 2.0, "color": "mark",
                "points": [{ "x": { "px": 8.0 }, "y": { "px": 20.0 } },
                    { "x": { "px": 28.0 }, "y": { "px": 8.0 } }] } } },
            { "when": [{ "selected": true }], "draw": { "polygon": { "color": "mark", "points": [
                { "x": { "px": 8.0 }, "y": { "px": 6.0 } }, { "x": { "px": 28.0 }, "y": { "px": 6.0 } },
                { "x": { "px": 8.0 }, "y": { "px": 26.0 } }] } } },
            { "when": [{ "pressed": true }], "draw": { "edge_band": { "side": "left",
                "thickness": { "px": 5.0 }, "color": "warning" } } }
        ] }"##;
        let recipes = ["button", "switch", "tab", "card"].map(|kind| format!("{kind:?}: {ops}"));
        // Original's own file, under another name and with recipes written into it.
        let theme = theme_with_recipes("recipes", &recipes.join(", "));
        assert!(skin::Kind::Button.recipe(&theme).is_some());
        let look = Look::new(Family::Mutator)
            .rest(ThemeColor::rgb(60, 70, 90))
            .edge(1, ThemeColor::rgb(130, 140, 160))
            .focus(2, ThemeColor::rgb(250, 200, 0))
            .mark(ThemeColor::rgb(220, 225, 235));
        let area = Area::new(10, 8, 60, 32);
        type Control = fn(&mut dyn Painter, &Theme, Area, &Look, State);
        let controls: [Control; 4] = [skin::button, skin::switch, skin::tab, skin::card];
        for scale in [1.0, 1.25, 2.0] {
            for control in controls {
                let draw = |theme: &Theme, state, rows: (i32, i32)| {
                    drawn(80, 50, scale, |canvas| {
                        let mut painter = CanvasPainter::new(canvas).with_rows(rows.0, rows.1);
                        control(&mut painter, theme, area, &look, state);
                    })
                };
                let whole = (i32::MIN, i32::MAX);
                let mut seen: Vec<Vec<u8>> = Vec::new();
                for state in [
                    State::REST,
                    State::REST.hovered(true),
                    State::REST.selected(true),
                    State::REST.pressed(true),
                    State::REST.focused(true),
                ] {
                    let pixels = draw(&theme, state, whole);
                    assert!(pixels != draw(&Theme::original(), state, whole));
                    assert!(!seen.contains(&pixels), "{state:?} at {scale}");
                    seen.push(pixels);
                }
                let cut = draw(&theme, State::REST.selected(true), (14, 20));
                let width = (80.0 * scale).round() as usize;
                for y in [(13.0 * scale) as usize, (20.0 * scale).ceil() as usize] {
                    assert_eq!(
                        at(&cut, width, width / 4, y),
                        [27, 18, 9],
                        "row {y} at {scale}"
                    );
                }
            }
        }
        // Inside the triangle, and past the side that slopes.
        let pixels = drawn(80, 50, 1.0, |canvas| {
            let mut painter = CanvasPainter::new(canvas);
            skin::card(
                &mut painter,
                &theme,
                area,
                &look,
                State::REST.selected(true),
            );
        });
        assert_eq!(at(&pixels, 80, 20, 16), [220, 225, 235]);
        assert_ne!(at(&pixels, 80, 36, 32), [220, 225, 235]);
    }

    /// The Mutator recolours the outline of a field or check box that has the keys. A recipe that
    /// paints the control over leaves that outline standing.
    #[test]
    fn a_focused_field_or_check_box_keeps_its_outline_under_a_recipe() {
        let flood = r##"{ "ops": [{ "draw": { "box": {
            "fill": { "solid": { "literal": "#203040" } } } } }] }"##;
        let theme = theme_with_recipes(
            "covering",
            &format!("\"field\": {flood}, \"check_box\": {flood}"),
        );
        assert!(skin::Kind::Field.recipe(&theme).is_some());
        assert!(skin::Kind::CheckBox.recipe(&theme).is_some());
        let area = Area::new(10, 8, 60, 32);
        type Control = fn(&mut dyn Painter, &Theme, Area, &Look, State);
        let dialogs = crate::skins::looks::dialogs::new_app_field;
        let boxes = crate::skins::looks::dialogs::new_app_checkbox;
        let controls: [(Control, &dyn Fn(bool) -> Look); 3] = [
            (skin::field, &dialogs),
            (skin::field, &crate::skins::looks::dialogs::template_message),
            (skin::check_box, &|focused| boxes(true, focused)),
        ];
        for (control, look) in controls {
            let draw = |focused: bool| {
                drawn(80, 50, 1.0, |canvas| {
                    let mut painter = CanvasPainter::new(canvas);
                    let state = State::REST.focused(focused);
                    control(&mut painter, &theme, area, &look(focused), state);
                })
            };
            let ring = look(true).edge.expect("an outline").color.rgb_channels();
            let (keyed, idle) = (draw(true), draw(false));
            for (x, y) in [(40, 8), (40, 39), (10, 24), (69, 24)] {
                assert_eq!(at(&keyed, 80, x, y), ring, "{x}, {y}");
                assert_eq!(at(&idle, 80, x, y), [0x20, 0x30, 0x40], "{x}, {y}");
            }
        }
    }

    /// The look's own corners, shadow and check mark reach a recipe in the Mutator as they reach the
    /// standard painter, and a pattern carries on from one plate to the next within the rows either
    /// is cut to.
    #[test]
    fn a_recipe_draws_the_look_s_own_shadow_and_mark_and_tiles_across_plates() {
        let leaf = r#"{ "draw": { "box": {
            "corners": { "form": "look", "keep": [true, false, true, false] },
            "fill": { "solid": "face" },
            "edge": { "width": { "edge": 1.0 }, "color": "border" },
            "glow": { "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0, "color": "glow" }
        } } }"#;
        let ticked = r#"{ "ops": [
            { "draw": { "box": { "corners": { "form": "look" }, "fill": { "solid": "face" },
                "edge": { "width": { "edge": 1.0 }, "color": "border" },
                "glow": { "look_offset": 1.0, "look_blur": 1.0, "look_spread": 1.0,
                    "color": "glow" } } } },
            { "when": [{ "selected": true, "family": "mutator" }],
              "draw": { "icon": { "color": "mark" } } }
        ] }"#;
        let recipes = theme_with_recipes(
            "written",
            &format!(
                r#""chat_bubble": {{ "ops": [{leaf}] }}, "check_box": {ticked},
                "card": {{ "ops": [{{ "draw": {{ "tiles": {{ "across": {{ "px": 8.0 }},
                    "down": {{ "px": 6.0 }}, "marks": [{{ "rect": {{ "width": {{ "px": 3.0 }},
                    "height": {{ "px": 2.0 }} }}, "color": "mark" }}] }} }} }}] }}"#
            ),
        );
        assert!(skin::Kind::ChatBubble.recipe(&recipes).is_some());
        assert!(skin::Kind::CheckBox.recipe(&recipes).is_some());
        assert!(skin::Kind::Card.recipe(&recipes).is_some());
        let standard = Theme::original();
        let look = Look::new(Family::Mutator)
            .rest(ThemeColor::rgb(60, 70, 90))
            .edge(1, ThemeColor::rgb(130, 140, 160))
            .corners(Corners::all(Corner::Round(7.0)))
            .glow(Some(Glow {
                offset: [1.0, 2.0],
                blur: 5.0,
                spread: 1.0,
                color: ThemeColor::rgba(250, 120, 10, 160),
            }))
            .mark(ThemeColor::rgb(220, 225, 235));
        let leaf_look = look.corners(Corners([
            Corner::Round(7.0),
            Corner::Square,
            Corner::Round(7.0),
            Corner::Square,
        ]));
        type Control = fn(&mut dyn Painter, &Theme, Area, &Look, State);
        for scale in [1.0, 1.25, 2.0] {
            for (control, area, reference_look) in [
                (
                    skin::chat_bubble as Control,
                    Area::new(10, 8, 60, 32),
                    &leaf_look,
                ),
                (skin::check_box as Control, Area::new(20, 12, 18, 18), &look),
            ] {
                for state in [State::REST, State::REST.selected(true)] {
                    let draw = |theme: &Theme, look: &Look| {
                        drawn(80, 50, scale, |canvas| {
                            control(&mut CanvasPainter::new(canvas), theme, area, look, state);
                        })
                    };
                    let recipe_pixels = draw(&recipes, &look);
                    assert!(
                        recipe_pixels == draw(&standard, reference_look),
                        "{area:?} {state:?} at {scale}"
                    );
                    if reference_look != &look {
                        assert!(
                            recipe_pixels != draw(&standard, &look),
                            "masked corners must differ from keeping all four at {scale}"
                        );
                    }
                }
            }
        }
        let plain = Look::new(Family::Mutator)
            .rest(ThemeColor::rgb(60, 70, 90))
            .mark(ThemeColor::rgb(220, 225, 235));
        let pixels = drawn(80, 50, 1.0, |canvas| {
            for (x, width) in [(5, 30), (35, 41)] {
                let mut painter = CanvasPainter::new(canvas).with_rows(6, 40);
                let area = Area::new(x, 3, width, 44);
                skin::card(&mut painter, &recipes, area, &plain, State::REST);
            }
        });
        for y in 0..50_usize {
            for x in 5..76_usize {
                let lit = (6..40).contains(&y) && x % 8 < 3 && y % 6 < 2;
                assert_eq!(at(&pixels, 80, x, y) == [220, 225, 235], lit, "{x}, {y}");
            }
        }
    }

    /// A polygon costs the graphics card a run for each change along a row rather than one
    /// rectangle for every pixel, and no corner reaches past what the window measures.
    #[test]
    fn a_polygon_is_a_bounded_number_of_runs_wherever_its_corners_are() {
        let diamond =
            [(50.0, 5.0), (95.0, 50.0), (50.0, 95.0), (5.0, 50.0)].map(|(x, y)| Point::new(x, y));
        let vast = [(-1e30, -1e30), (1e30, -1e30), (1e30, 1e30), (-1e30, 1e30)]
            .map(|(x, y)| Point::new(x, y));
        let ink = ThemeColor::rgb(220, 225, 235);
        let commands = |points: &[Point], color| {
            let mut scene = gpu_scene::Scene::default();
            let mut canvas = Canvas::gpu(200, 200, 2.0, &mut scene);
            CanvasPainter::new(&mut canvas).polygon(points, color);
            CanvasPainter::new(&mut canvas).stroke(points[0], points[1], 2.0, color);
            assert!(!scene.overflowed);
            scene.commands.len()
        };
        let stroke = |points: &[Point], color| {
            let mut scene = gpu_scene::Scene::default();
            let mut canvas = Canvas::gpu(200, 200, 2.0, &mut scene);
            CanvasPainter::new(&mut canvas).stroke(points[0], points[1], 2.0, color);
            scene.commands.len()
        };
        let runs = commands(&diamond, ink) - stroke(&diamond, ink);
        // 180 rows, each solid in the middle with a few smoothed pixels at either end.
        assert!((180..=180 * 7).contains(&runs), "{runs}");
        assert_eq!(commands(&vast, ink) - stroke(&vast, ink), 200);
        assert_eq!(commands(&diamond, ink.with_alpha(0)), 0);

        let empty = drawn(100, 100, 2.0, |_| {});
        for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut broken = diamond;
            broken[1].x = odd;
            assert_eq!(commands(&broken, ink), 0, "{odd}");
            let pixels = drawn(100, 100, 2.0, |canvas| {
                CanvasPainter::new(canvas).polygon(&broken, ink);
                CanvasPainter::new(canvas).stroke(broken[0], broken[1], 2.0, ink);
            });
            assert!(pixels == empty);
        }
        let pixels = drawn(100, 100, 2.0, |canvas| {
            CanvasPainter::new(canvas).polygon(&vast, ink);
        });
        assert!(pixels.chunks(4).all(|pixel| pixel[..3] == [235, 225, 220]));
    }

    #[test]
    fn the_painters_tick_is_the_tick_the_window_drew() {
        let area = Area::new(4, 6, 18, 18);
        let ink = Color(240, 241, 245);
        let skinned = drawn(30, 30, 1.5, |canvas| {
            let mut painter = CanvasPainter::new(canvas);
            painter.part(Part::Mark);
            painter.icon(area, Icon::Check, theme_color(ink));
        });
        let original = drawn(30, 30, 1.5, |canvas| {
            let (x, y, size) = (area.x as f32, area.y as f32, area.width as f32);
            let first = (x + size * 0.24, y + size * 0.52);
            let corner = (x + size * 0.43, y + size * 0.72);
            let last = (x + size * 0.78, y + size * 0.30);
            super::super::blend_shape(
                canvas,
                canvas_area(area),
                i32::MIN,
                i32::MAX,
                ink,
                &[x, y, size],
                |px, py| {
                    segment_distance(px, py, first, corner, 1.0)
                        .min(segment_distance(px, py, corner, last, 1.0))
                },
            );
        });
        assert!(skinned == original);
    }

    /// A skin's words are set in the face the theme gives their role — a
    /// title in its heading face, numerals in its face for them — and as a
    /// label under a theme that names none, as under Original.
    #[test]
    fn a_skin_s_words_are_set_in_the_face_their_role_names() {
        use crate::test_support::test_font;
        use seeddesk_ui::appearance::theme::{
            Face, FaceRole, Faces, Published, TextStyle, ThemeName,
        };
        use seeddesk_ui::appearance::{self, Accent, Snapshot};

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let font = test_font();
        let words = |face| {
            drawn(90, 30, 1.0, |canvas| {
                CanvasPainter::new(canvas).with_font(&font).text(
                    Area::new(4, 4, 82, 22),
                    &Text {
                        text: "Mark 42",
                        style: TextStyle::new(14.0, 18),
                        color: ThemeColor::rgb(230, 230, 230),
                        align: skin::Align::Center,
                        face,
                    },
                );
            })
        };
        appearance::adopt(Snapshot::default());
        let label = words(FaceRole::Interface);
        assert_ne!(label, drawn(90, 30, 1.0, |_| {}), "words were set");
        for role in [FaceRole::Heading, FaceRole::Display, FaceRole::Monospace] {
            assert!(
                words(role) == label,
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
        snapshot.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot);
        assert!(words(FaceRole::Interface) == label);
        let (heading, display) = (words(FaceRole::Heading), words(FaceRole::Display));
        assert!(heading != label, "a title is set in the heading face");
        assert!(display != label, "numerals are set in their own face");
        assert!(heading != display);
        assert!(
            words(FaceRole::Monospace) == label,
            "a skin's monospace label is set as a label"
        );
    }

    /// Original with its `icons` part edited, adopted on this thread for as
    /// long as the guard is held.
    fn adopting_icon_style(
        edit: impl FnOnce(&mut seeddesk_ui::appearance::theme::Icons),
    ) -> impl Drop {
        struct Restore(seeddesk_ui::appearance::Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                seeddesk_ui::appearance::adopt(self.0.clone());
            }
        }
        let restore = Restore(seeddesk_ui::appearance::current());
        let mut theme = Theme::original();
        edit(&mut theme.icons);
        let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
        snapshot.theme = Some(Arc::new(seeddesk_ui::appearance::theme::Published {
            accent: snapshot.preferences.accent,
            theme,
        }));
        seeddesk_ui::appearance::adopt(snapshot);
        restore
    }

    /// Every member of the icon set is drawn, inside its box; a theme that
    /// draws the set in another style draws the window's own controls the
    /// set's way, and Original keeps the marks the window drew.
    #[test]
    fn the_painter_draws_every_member_of_the_set_in_the_theme_s_style() {
        let ink = Color(240, 241, 245);
        let mark = |icon: Icon| {
            drawn(40, 40, 1.5, |canvas| {
                let mut painter = CanvasPainter::new(canvas);
                painter.part(Part::Mark);
                painter.icon(Area::new(8, 8, 24, 24), icon, theme_color(ink));
            })
        };
        let ground = drawn(40, 40, 1.5, |_| {});
        // The box, one logical pixel wider each way, in device pixels.
        let reach = 10..50;
        for icon in Icon::all() {
            let pixels = mark(icon);
            assert!(pixels != ground, "{icon:?} draws something");
            for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (index % 60, index / 60);
                if !(reach.contains(&x) && reach.contains(&y)) {
                    assert_eq!(*pixel, GROUND, "{icon:?} at {x},{y}");
                }
            }
        }
        let controls = [Icon::Close, Icon::Minimize, Icon::Maximize, Icon::Restore];
        let original = controls.map(mark);
        {
            let _style = adopting_icon_style(|icons| {
                icons.stroke = 1.6;
                icons.corners = seeddesk_ui::appearance::theme::IconCorners::Cut;
            });
            for (icon, original) in controls.iter().zip(&original) {
                assert!(mark(*icon) != *original, "{icon:?} follows the style");
            }
        }
        assert!(controls.map(mark) == original);
    }
}
