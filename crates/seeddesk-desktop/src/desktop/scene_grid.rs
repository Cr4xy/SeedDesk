//! Broker rejects scene elements extending outside displays; use clipped_to for overhang marks.

use super::*;
use seeddesk_shell_paint::primitives::scene_within;
use seeddesk_ui::appearance::skin::{Area, Corners, Icon, Image, Painter, Point, Shaped, Text};
use seeddesk_ui::appearance::theme::Color;

pub(super) fn grid_area(rectangle: SceneRect) -> Area {
    Area::new(rectangle.x, rectangle.y, rectangle.width, rectangle.height)
}

fn scene_rect(area: Area) -> SceneRect {
    SceneRect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    }
}

/// The whole logical pixels a box on the scene grid stands on, at least in
/// part.
fn logical(area: Area) -> Area {
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let left = i64::from(area.x).div_euclid(unit);
    let top = i64::from(area.y).div_euclid(unit);
    let right = (i64::from(area.x) + i64::from(area.width.max(0)) + unit - 1).div_euclid(unit);
    let bottom = (i64::from(area.y) + i64::from(area.height.max(0)) + unit - 1).div_euclid(unit);
    let whole = |value: i64| i32::try_from(value).expect("a scene coordinate in pixels fits i32");
    Area::new(
        whole(left),
        whole(top),
        whole(right - left),
        whole(bottom - top),
    )
}

/// The skins' [`Painter`] over boxes measured on the scene grid, on one
/// display's grid for whatever it hands the ordinary painter.
pub(super) struct GridPainter<'a> {
    solids: &'a mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    clip: Option<&'a [Rect]>,
    /// In the units of the scene grid.
    spared: Option<Area>,
}

impl<'a> GridPainter<'a> {
    pub(super) fn new(solids: &'a mut Vec<SolidSceneElement>, grid: OutputGrid) -> Self {
        Self {
            solids,
            grid,
            clip: None,
            spared: None,
        }
    }

    /// Clips painted elements to display rects: boxes spanning displays are split into per-display
    /// pieces, and off-screen regions are dropped.
    pub(super) fn clipped_to(mut self, clip: &'a [Rect]) -> Self {
        self.clip = Some(clip);
        self
    }

    /// The ordinary painter, for what cannot be laid down on the scene grid,
    /// cut as this one is.
    fn logical(&mut self) -> ScenePainter<'_> {
        let spared = self.spared.map(logical);
        let painter = ScenePainter::solids(self.solids, self.grid);
        let mut painter = match self.clip {
            Some(clip) => painter.clipped_to(clip),
            None => painter,
        };
        painter.cast_outside(spared);
        painter
    }
}

impl Painter for GridPainter<'_> {
    fn unit(&self) -> i32 {
        SCENE_UNITS_PER_PIXEL
    }

    fn cast_outside(&mut self, inner: Option<Area>) {
        self.spared = inner;
    }

    fn density(&self) -> f32 {
        self.grid.scale()
    }

    fn dialog_plate(&mut self, area: Area) {
        // Scene units, rounded outward to whole logical pixels.
        let unit = SCENE_UNITS_PER_PIXEL;
        let x = area.x.div_euclid(unit);
        let y = area.y.div_euclid(unit);
        let right = (area.x + area.width + unit - 1).div_euclid(unit);
        let bottom = (area.y + area.height + unit - 1).div_euclid(unit);
        shown_text::record_dialog(
            Rect {
                x,
                y,
                width: right - x,
                height: bottom - y,
            },
            self.solids.len(),
        );
    }

    fn fill(&mut self, area: Area, color: Color) {
        let rectangle = scene_rect(area);
        let rgba = color.premultiplied();
        let Some(clip) = self.clip else {
            push_scene_rectangle(self.solids, rectangle, rgba);
            return;
        };
        for (index, display) in clip.iter().enumerate() {
            // A mirrored display is named twice and shows the same piece.
            if clip[..index].contains(display) {
                continue;
            }
            if let Some(piece) = scene_within(rectangle, *display) {
                push_scene_rectangle(self.solids, piece, rgba);
            }
        }
    }

    fn shaped(&mut self, shaped: &Shaped) {
        let Some(face) = shaped.fill.solid().filter(|_| shaped.is_plain()) else {
            self.logical().shaped(&Shaped {
                area: logical(shaped.area),
                ..*shaped
            });
            return;
        };
        self.fill(shaped.area, face);
        if let Some(edge) = shaped.edge {
            let width = edge.width as i32 * SCENE_UNITS_PER_PIXEL;
            if width > 0 {
                for band in shaped.area.edges(width) {
                    self.fill(band, edge.color);
                }
            }
        }
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        let unit = SCENE_UNITS_PER_PIXEL as f32;
        let logical = |point: Point| Point::new(point.x / unit, point.y / unit);
        self.logical()
            .stroke(logical(from), logical(to), width, color);
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        let unit = SCENE_UNITS_PER_PIXEL as f32;
        let points: Vec<Point> = points
            .iter()
            .map(|point| Point::new(point.x / unit, point.y / unit))
            .collect();
        self.logical().polygon(&points, color);
    }

    fn text(&mut self, area: Area, text: &Text<'_>) {
        self.logical().text(logical(area), text);
    }

    fn image(&mut self, area: Area, image: &Image<'_>) {
        self.logical().image(logical(area), image);
    }

    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        self.logical().icon(logical(area), icon, color);
    }

    /// A square backdrop is placed exactly where it stands on the scene
    /// grid, so a veil cut round a program's widget blurs to the widget's
    /// edge; anything else is its tint.
    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: Color) {
        if corners.is_square()
            && self
                .logical()
                .place_square_backdrop(scene_rect(area), blur, tint)
        {
            return;
        }
        self.shaped(&Shaped {
            corners,
            ..Shaped::plain(area, tint)
        });
    }
}
