//! Book furniture and word placements. Everything here is ink, never a
//! label, input target, or part of the shell's copyable text record.
use super::*;
use theme::Color;

fn block(width: i32, height: i32, mut pixel: impl FnMut(i32, i32) -> [u8; 4]) -> Arc<RasterImage> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&pixel(x, y));
        }
    }
    let (width, height) = (width as u32, height as u32);
    Arc::new(RasterImage {
        width,
        height,
        id: raster_image_identity(width, height, &pixels),
        pixels: pixels.into(),
    })
}

fn surround(side: i32, rubric: Color, paper: Color) -> Arc<RasterImage> {
    block(side, side, |x, y| {
        let u = x.min(side - 1 - x) * 100 / side;
        let v = y.min(side - 1 - y) * 100 / side;
        let d = u.min(v);
        let r = (u - 12).pow(2) + (v - 12).pow(2);
        let colour = if d <= 2 || d == 5 || ((u - 12).abs() + (v - 12).abs() < 8 && r >= 5) {
            rubric
        } else if (u - 50).pow(2) + (v - 50).pow(2) > 42 * 42 && d >= 7 && (x + y) % 4 == 0 {
            rubric.with_alpha(90)
        } else {
            paper
        };
        colour.premultiplied()
    })
}

fn flower(width: i32, height: i32, colour: Color) -> Arc<RasterImage> {
    block(width, height, |x, y| {
        let u = (2 * x + 1 - width).abs() * 60 / width;
        let v = (2 * y + 1 - height).abs() * 14 / height;
        if (u + v * 2 < 12 && u + v * 2 > 5)
            || (u < 3 && v < 13)
            || (u > 8 && v <= 1 && u < 54)
            || (u - 55).pow(2) + v * v < 12
            || [14, 25, 36].into_iter().any(|s| {
                let d = u - s;
                (d - 5).pow(2) + 2 * (v - 3 - d / 2).pow(2) < 24
            })
        {
            colour.premultiplied()
        } else {
            [0; 4]
        }
    })
}

pub(super) struct Blocks {
    frame: Arc<RasterImage>,
    flower: Arc<RasterImage>,
}

impl Blocks {
    pub fn new(sheet: Sheet) -> Self {
        let Sheet { page, grid } = sheet;
        let shell = &theme::current().palette.shell;
        let unit = grid.device_offset(page.pitch);
        let rubric = shell.focus_border;
        Self {
            frame: surround(
                grid.device_offset(3 * page.pitch),
                rubric,
                shell.desktop_background,
            ),
            flower: flower(unit * 4, unit, rubric),
        }
    }
}

pub(super) struct Press<'a> {
    pub solids: Vec<SolidSceneElement>,
    pub images: Vec<RasterSceneElement>,
    sheet: Sheet,
    blocks: &'a Blocks,
    ink: Color,
    rubric: Color,
}

impl<'a> Press<'a> {
    pub fn new(sheet: Sheet, blocks: &'a Blocks) -> Self {
        let shell = &theme::current().palette.shell;
        Self {
            solids: Vec::with_capacity(68),
            images: Vec::with_capacity(140),
            sheet,
            blocks,
            ink: shell.text,
            rubric: shell.focus_border,
        }
    }

    fn stroke(&mut self, x: i32, y: i32, width: i32, height: i32, colour: Color) -> Option<()> {
        let grid = self.sheet.grid;
        let rectangle = grid.device_rect(x, y, width, height);
        if !rectangle.fits(grid.output) {
            return None;
        }
        self.solids.push(SolidSceneElement {
            rectangle,
            rgba: colour.premultiplied(),
            pointer_opaque: false,
        });
        Some(())
    }

    fn place(&mut self, image: &Arc<RasterImage>, x: i32, y: i32) -> Option<()> {
        let grid = self.sheet.grid;
        let rectangle = grid.device_rect(x, y, image.width as i32, image.height as i32);
        if !rectangle.fits(grid.output) {
            return None;
        }
        self.images.push(RasterSceneElement {
            solid_elements_before: 0,
            rectangle,
            image: image.clone(),
            pointer_opaque: false,
        });
        Some(())
    }

    pub fn word(&mut self, font: ShellFont, word: &str, x: i32, y: i32) -> Option<()> {
        let grid = self.sheet.grid;
        let raster = text_raster(font, word, self.ink.to_rgba(), grid)?;
        self.place(
            &raster.image,
            grid.device_x(x) + raster.left,
            grid.device_y(y) + raster.top,
        )
    }

    pub fn initial(&mut self, area: Rect, letter: &str) -> Option<()> {
        let grid = self.sheet.grid;
        let font = ShellFont {
            face: theme::Face::DejavuSerif,
            size: area.height as f32 * 0.91,
            line_height: area.height,
        };
        let raster = text_raster(font, letter, self.rubric.to_rgba(), grid)?;
        let x = grid.device_x(area.x);
        let y = grid.device_y(area.y);
        let side = self.blocks.frame.width as i32;
        self.place(
            &raster.image,
            x + (side - raster.image.width as i32) / 2,
            y + (side - raster.image.height as i32) / 2,
        )?;
        self.place(&self.blocks.frame, x, y)
    }

    pub fn stationery(&mut self, heads: [&str; 2], cuts: &[Rect]) -> Option<()> {
        let Sheet { grid, page } = self.sheet;
        for (index, col) in page.columns().enumerate() {
            let x = grid.device_x(col.x);
            let left = index == 0;
            let pitch = page.pitch;
            let head_size = if left { pitch } else { page.size * 2 / 3 };
            let heading = ShellFont {
                face: theme::Face::DejavuSerif,
                size: head_size as f32,
                line_height: pitch,
            };
            let colour = if left { self.rubric } else { self.ink };
            let title = text_raster(heading, heads[index], colour.to_rgba(), grid)?;
            let width = grid.device_offset(col.width);
            let line = grid.device_y(col.y - pitch / 2);
            let position = if left {
                x
            } else {
                x + width - title.image.width as i32
            };
            let top = line - grid.device_offset(pitch / 3) - title.image.height as i32;
            let clear = |image: &RasterImage, x, y| {
                let bounds = grid.device_rect(x, y, image.width as i32, image.height as i32);
                !cuts.iter().any(|&r| bounds.intersects(r))
            };
            if (title.image.width as i32) <= width && clear(&title.image, position, top) {
                self.place(&title.image, position, top)?;
            }
            let weight = grid.device_offset(1).max(1);
            self.stroke(x, line, width, 2 * weight, self.ink)?;
            self.stroke(x, line + 4 * weight, width, weight, self.rubric)?;
            let bottom = grid.device_y(col.bottom());
            let folio = text_raster(
                ShellFont {
                    size: page.size as f32 * 0.78,
                    ..heading
                },
                if left { "I" } else { "II" },
                self.ink.to_rgba(),
                grid,
            )?;
            let position = if left {
                x
            } else {
                x + width - folio.image.width as i32
            };
            let middle = bottom + grid.device_offset(pitch / 2);
            let top = middle - folio.image.height as i32 / 2;
            if clear(&folio.image, position, top) {
                self.place(&folio.image, position, top)?;
            }
            let flower = &self.blocks.flower;
            // Keep the ornament whole when a window covers the spine.
            let spare = width - flower.width as i32;
            let inset = grid.device_offset(pitch);
            let top = middle - flower.height as i32 / 2;
            if spare >= 2 * inset {
                for offset in [spare / 2, if left { inset } else { spare - inset }] {
                    if clear(flower, x + offset, top) {
                        self.place(flower, x + offset, top)?;
                        break;
                    }
                }
            }
            let rule_ink = self.ink.with_alpha(26);
            for row in 1..=col.height / pitch {
                let y = grid.device_y(col.y + row * pitch) - weight / 2;
                self.stroke(x, y, width, weight, rule_ink)?;
            }
        }
        Some(())
    }
}
