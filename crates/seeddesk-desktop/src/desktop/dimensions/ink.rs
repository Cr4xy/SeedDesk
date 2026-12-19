//! Device-aligned blueprint. Only the ten individual figures and a fixed
//! unit can enter the shell's raster cache. A measured value never does.
use super::*;
use layout::{Axis, Dimension, Plan};
use theme::Color;

#[derive(Default)]
pub(super) struct Art {
    pub solids: Vec<SolidSceneElement>,
    pub images: Vec<RasterSceneElement>,
}

struct Pen {
    grid: OutputGrid,
    font: ShellFont,
    advance: i32,
    art: Art,
}

impl Pen {
    fn device_box(&self, r: Rect) -> Rect {
        let x = self.grid.device_x(r.x);
        let y = self.grid.device_y(r.y);
        Rect {
            x,
            y,
            width: self.grid.device_x(r.right()) - x,
            height: self.grid.device_y(r.bottom()) - y,
        }
    }

    fn stroke(&mut self, r: Rect, ink: Color) {
        self.art.solids.push(SolidSceneElement {
            rectangle: self.grid.device_rect(r.x, r.y, r.width, r.height),
            rgba: ink.premultiplied(),
            pointer_opaque: false,
        });
    }

    // A crisp major and minor blueprint ruling with a sheet border, registered
    // to one corner of the sheet. Keep the number of strokes bounded even on a
    // very large display.
    fn paper(&mut self, area: Rect, ink: Color) {
        let paper = self.device_box(area);
        if paper.width <= 0 || paper.height <= 0 {
            return;
        }
        let unit = self.grid.device_offset(1).max(1);
        let edge = unit.min(paper.width).min(paper.height);
        for axis in [Axis::Across, Axis::Down] {
            let r = axis.orient(paper);
            let (border_x, border_w) = if axis == Axis::Down {
                (r.x + edge, r.width - 2 * edge)
            } else {
                (r.x, r.width)
            };
            if border_w > 0 {
                self.stroke(
                    axis.orient(Rect {
                        x: border_x,
                        y: r.y,
                        width: border_w,
                        height: edge,
                    }),
                    ink.with_alpha(118),
                );
                if r.height > edge {
                    self.stroke(
                        axis.orient(Rect {
                            x: border_x,
                            y: r.bottom() - edge,
                            width: border_w,
                            height: edge,
                        }),
                        ink.with_alpha(118),
                    );
                }
            }
            let step = self.grid.device_offset(40).max((r.height + 63) / 64);
            let inner_w = r.width - 2 * edge;
            let tick = self.grid.device_offset(10).min(inner_w.max(0));
            for n in 1..=r.height / step {
                let y = r.y + n * step;
                let major = n % 5 == 0;
                let thickness = if major { edge } else { 1 };
                if y + thickness > r.bottom() - edge {
                    break;
                }
                if major && tick > 0 && inner_w > 2 * tick {
                    for x in [r.x + edge, r.right() - edge - tick] {
                        self.stroke(
                            axis.orient(Rect {
                                x,
                                y,
                                width: tick,
                                height: thickness,
                            }),
                            ink.with_alpha(164),
                        );
                    }
                    self.stroke(
                        axis.orient(Rect {
                            x: r.x + edge + tick,
                            y,
                            width: inner_w - 2 * tick,
                            height: thickness,
                        }),
                        ink.with_alpha(72),
                    );
                } else if inner_w > 0 {
                    self.stroke(
                        axis.orient(Rect {
                            x: r.x + edge,
                            y,
                            width: inner_w,
                            height: thickness,
                        }),
                        ink.with_alpha(if major { 72 } else { 38 }),
                    );
                }
            }
        }
    }

    fn label(&mut self, line: Dimension, colour: Color) -> Option<Rect> {
        let r = self.device_box(line.bounds);
        debug_assert_eq!(line.axis.orient(r).width, line.length());
        let value = line.length().to_string();
        let unit_font = ShellFont {
            size: self.font.size * 0.78,
            ..self.font
        };
        let unit = text_raster(unit_font, "px", colour.to_rgba(), self.grid)?;
        let width = self.advance * value.len() as i32 + self.advance / 2 + unit.image.width as i32;
        let mut x = r.x + (r.width - width) / 2;
        let y = r.y + r.height / 2;
        let zero = text_raster(self.font, "0", colour.to_rgba(), self.grid)?;
        let top = y - zero.image.height as i32 / 2 - zero.top;
        let mut place = |raster: &TextRaster, left: i32, top: i32| {
            let image = &raster.image;
            let rectangle =
                self.grid
                    .device_rect(left, top, image.width as i32, image.height as i32);
            if !rectangle.fits(line.bounds) {
                return None;
            }
            self.art.images.push(RasterSceneElement {
                solid_elements_before: 0,
                rectangle,
                image: image.clone(),
                pointer_opaque: false,
            });
            Some(())
        };
        for i in 0..value.len() {
            let digit = text_raster(self.font, &value[i..=i], colour.to_rgba(), self.grid)?;
            place(&digit, x + digit.left, top + digit.top)?;
            x += self.advance;
        }
        let unit_y = y + zero.image.height as i32 / 2 - (unit.image.height as i32 * 3 / 4);
        place(&unit, x + self.advance / 2, unit_y)?;
        Some(Rect {
            x: r.x + (r.width - width) / 2,
            y: y - self.grid.device_offset(self.font.line_height) / 2,
            width,
            height: self.grid.device_offset(self.font.line_height),
        })
    }

    // Break each dimension rule for its lettering. At either end an
    // extension line and a tapered head point to the edge. A matched
    // pair gains two chisel cuts across each arm as well as the accent.
    fn dimension(&mut self, line: Dimension) -> Option<()> {
        let shell = &theme::current().palette.shell;
        let colour = if line.equal {
            shell.focus_border
        } else {
            shell.text
        };
        let axis = line.axis;
        let label = axis.orient(self.label(line, shell.text)?);
        let r = axis.orient(self.device_box(line.bounds));
        let mid = r.y + r.height / 2;
        let unit = self.grid.device_offset(1).max(1);
        let px = |n| self.grid.device_offset(n);
        let witness = px(13);
        let max_head = px(12);
        let ends = [
            (r.x + px(3), label.x - px(6), 1),
            (r.right() - px(3), label.right() + px(6), -1),
        ];
        let mut rule = |x, y, width, height| {
            self.stroke(
                axis.orient(Rect {
                    x,
                    y,
                    width,
                    height,
                }),
                colour,
            );
        };
        for (tip, stop, direction) in ends {
            let segment = |offset: i32, width: i32| {
                if direction > 0 {
                    tip + offset
                } else {
                    tip - offset - width
                }
            };
            let length = (stop - tip) * direction;
            if length < 6 {
                return None;
            }
            rule(segment(0, length), mid - unit / 2, length, unit);
            rule(segment(0, unit), mid - witness, unit, witness * 2);
            // Rounded stroke*12 can overshoot arm at fractional scale; clamp to device length.
            let head = max_head.min(if line.equal { length / 2 } else { length });
            for step in 1..=3 {
                let half = step * unit;
                let offset = head * step / 4;
                let run = head - offset;
                rule(segment(offset, run), mid - half, run, 2 * half);
            }
            if line.equal {
                let spare = length - head;
                let w = (unit * 2).min(spare / 3);
                let first = head + (spare - 3 * w) / 2;
                for offset in [first, first + 2 * w] {
                    rule(segment(offset, w), mid - unit * 5, w, unit * 10);
                }
            }
        }
        Some(())
    }
}

pub(super) fn draw(
    spec: Dimensions,
    area: Rect,
    grid: OutputGrid,
    windows: &mut [Rect],
) -> Option<Art> {
    let mut pen = Pen {
        grid,
        font: ShellFont {
            face: theme::Face::JetbrainsMono,
            size: 0.0,
            line_height: 0,
        },
        advance: 0,
        art: Art::default(),
    };
    let size = visual::metric(i32::from(spec.size));
    if windows.len() >= 2 && grid.device_offset(size) <= 96 {
        let font = ShellFont {
            face: theme::Face::JetbrainsMono,
            size: size as f32,
            line_height: size + 4,
        };
        let advance = shell_line(font, "0").width;
        let plan = Plan {
            area,
            grid,
            spec,
            advance: advance.ceil() as i32,
            height: font.line_height,
        };
        pen.font = font;
        pen.advance = (advance * grid.scale()).round() as i32;
        for line in plan.solve(windows) {
            let solids = pen.art.solids.len();
            let images = pen.art.images.len();
            if pen.dimension(line).is_none() {
                pen.art.solids.truncate(solids);
                pen.art.images.truncate(images);
            }
        }
    }
    pen.paper(area, theme::current().palette.shell.text);
    (!pen.art.solids.is_empty() || !pen.art.images.is_empty()).then_some(pen.art)
}
