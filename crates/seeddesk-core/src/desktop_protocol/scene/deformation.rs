//! A window, or a run of shell art, drawn bent.
//!
//! A presentation fades, scales and moves what it presents as one flat
//! rectangle. A [`Deformation`] bends that rectangle first: a lattice of
//! control points laid evenly over its `frame`, each moved by an offset, and
//! everything between them carried along — smoothly through the points, or
//! straight between them. The broker draws each surface the presentation
//! holds as a fine mesh whose corners follow the lattice, so a window can
//! fold, curl, swirl into its button, wobble or turn about in perspective
//! while its program goes on drawing into it. Each control point may also
//! shade what it carries darker or lighter, so a fold or a curl reads as one.
//!
//! What the lattice looks like at a moment is the generation's: the broker
//! knows no fold or genie, only points. A deformation that changes is a list
//! of lattices taken every `step_micros` on the clock of the presentation's
//! own track ([`super::PresentationTrack`]), which the broker interpolates at
//! every frame it presents, as it interpolates the track's samples.
use super::*;
use anyhow::ensure;

pub const MIN_LATTICE_SIDE: u8 = 2;
pub const MAX_LATTICE_SIDE: u8 = 9;
pub const MAX_DEFORMATION_FRAMES: usize = 64;
/// The most control points every deformation of one scene holds together,
/// counting each of their lattices.
pub const MAX_DEFORMATION_POINTS: usize = 65_536;
/// The darkest, and as negative the lightest, a control point shades what it
/// carries, in thousandths of the way to black or white.
pub const MAX_DEFORMATION_SHADE: i16 = 1000;

/// Lattice deformation applied before fade, scale, and translation: lattice[0]x[1] control points
/// laid evenly over frame from top-left to bottom-right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deformation {
    pub lattice: [u8; 2],
    /// Pre-bend scene-grid [left, top, width, height] under the lattice; points outside clamp to
    /// the nearest lattice edge.
    pub frame: [i32; 4],
    /// Whether the bend passes smoothly through the control points
    /// (Catmull-Rom), or runs straight between them, keeping a crease on
    /// the lattice's lines.
    #[serde(default, skip_serializing_if = "is_false")]
    pub smooth: bool,
    /// Whether a window bent and nothing else — fully opaque, at its own
    /// size and place, drawn through no effect — goes on taking input where
    /// it stands unbent, as a window wobbling after a drag does.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keeps_input: bool,
    pub step_micros: u32,
    pub frames: Vec<DeformationFrame>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeformationFrame {
    /// How far each control point is moved from where it stands unbent, on
    /// the scene grid, row by row from the top left.
    pub offsets: Vec<[i32; 2]>,
    /// Per-point shade in permille (+ toward black, - toward white); empty means unshaded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shade: Vec<i16>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

impl Deformation {
    #[must_use]
    pub fn lattice_points(&self) -> usize {
        usize::from(self.lattice[0]) * usize::from(self.lattice[1])
    }

    #[must_use]
    pub fn points(&self) -> usize {
        self.lattice_points().saturating_mul(self.frames.len())
    }

    #[must_use]
    pub fn duration_micros(&self) -> u64 {
        u64::from(self.step_micros) * (self.frames.len().saturating_sub(1) as u64)
    }

    #[must_use]
    pub fn finished(&self, elapsed_micros: u64) -> bool {
        elapsed_micros >= self.duration_micros()
    }

    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.frames.iter().all(|frame| {
            frame.offsets.iter().all(|offset| *offset == [0, 0])
                && frame.shade.iter().all(|shade| *shade == 0)
        })
    }

    /// The deformation as it stands `elapsed_micros` along its track: one
    /// lattice, the two around that moment mixed in proportion and rounded
    /// to the nearest unit, the first before it and the last after.
    #[must_use]
    pub fn at(&self, elapsed_micros: u64) -> Self {
        let step = u64::from(self.step_micros.max(1));
        let index = usize::try_from(elapsed_micros / step).unwrap_or(usize::MAX);
        let last = self.frames.len().saturating_sub(1);
        let frame = match (
            self.frames.get(index.min(last)),
            self.frames.get(index.saturating_add(1)),
        ) {
            (Some(from), Some(to)) => {
                let along = i64::try_from(elapsed_micros % step).unwrap_or(0);
                let step = i64::try_from(step).unwrap_or(i64::MAX);
                let mix = |from: i64, to: i64| {
                    let span = (to - from) * along;
                    from + (span + span.signum() * step / 2) / step
                };
                let shade = if from.shade.is_empty() && to.shade.is_empty() {
                    Vec::new()
                } else {
                    (0..self.lattice_points())
                        .map(|point| {
                            let at = |frame: &DeformationFrame| {
                                i64::from(frame.shade.get(point).copied().unwrap_or(0))
                            };
                            mix(at(from), at(to)).clamp(
                                -i64::from(MAX_DEFORMATION_SHADE),
                                i64::from(MAX_DEFORMATION_SHADE),
                            ) as i16
                        })
                        .collect()
                };
                DeformationFrame {
                    offsets: from
                        .offsets
                        .iter()
                        .zip(&to.offsets)
                        .map(|(from, to)| {
                            [0, 1].map(|axis| {
                                mix(i64::from(from[axis]), i64::from(to[axis]))
                                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                                    as i32
                            })
                        })
                        .collect(),
                    shade,
                }
            }
            (Some(only), None) => only.clone(),
            _ => self.frames.last().cloned().unwrap_or(DeformationFrame {
                offsets: Vec::new(),
                shade: Vec::new(),
            }),
        };
        // A lattice shading nothing is written with no shade, as its own
        // frames are.
        let frame = if frame.shade.iter().all(|shade| *shade == 0) {
            DeformationFrame {
                shade: Vec::new(),
                ..frame
            }
        } else {
            frame
        };
        Self {
            frames: vec![frame],
            ..self.clone()
        }
    }

    /// Evaluates the first lattice at unbent scene-grid point, returning (offset, shade in [-1.0
    /// white, 1.0 black]); outside points clamp to the nearest edge.
    #[must_use]
    pub fn displacement(&self, point: [f64; 2]) -> ([f64; 2], f32) {
        let Some(frame) = self.frames.first() else {
            return ([0.0, 0.0], 0.0);
        };
        let [columns, rows] = self.lattice.map(usize::from);
        if columns < 2 || rows < 2 || frame.offsets.len() != columns * rows {
            return ([0.0, 0.0], 0.0);
        }
        let [left, top, width, height] = self.frame.map(f64::from);
        let across = if width > 0.0 {
            ((point[0] - left) / width).clamp(0.0, 1.0) * (columns - 1) as f64
        } else {
            0.0
        };
        let down = if height > 0.0 {
            ((point[1] - top) / height).clamp(0.0, 1.0) * (rows - 1) as f64
        } else {
            0.0
        };
        let offset = |column: isize, row: isize, axis: usize| {
            let column = column.clamp(0, columns as isize - 1) as usize;
            let row = row.clamp(0, rows as isize - 1) as usize;
            f64::from(frame.offsets[row * columns + column][axis])
        };
        let (column, along) = cell(across, columns);
        let (row, below) = cell(down, rows);
        let moved = [0, 1].map(|axis| {
            if self.smooth {
                let line = |row: isize| {
                    catmull_rom(
                        [-1, 0, 1, 2].map(|step| offset(column + step, row, axis)),
                        along,
                    )
                };
                catmull_rom([-1, 0, 1, 2].map(|step| line(row + step)), below)
            } else {
                let line = |row: isize| {
                    offset(column, row, axis) * (1.0 - along)
                        + offset(column + 1, row, axis) * along
                };
                line(row) * (1.0 - below) + line(row + 1) * below
            }
        });
        let shade = if frame.shade.len() == columns * rows {
            let shade = |column: isize, row: isize| {
                let column = column.clamp(0, columns as isize - 1) as usize;
                let row = row.clamp(0, rows as isize - 1) as usize;
                f64::from(frame.shade[row * columns + column])
            };
            let line =
                |row: isize| shade(column, row) * (1.0 - along) + shade(column + 1, row) * along;
            ((line(row) * (1.0 - below) + line(row + 1) * below) / 1000.0) as f32
        } else {
            0.0
        };
        (moved, shade.clamp(-1.0, 1.0))
    }

    /// Conservative scene-grid [left, top, width, height] bounds after bending by the first
    /// lattice, sampled at <= step and padded by margin for smooth-curve overshoot between samples.
    #[must_use]
    pub fn bent_bounds(&self, rectangle: [f64; 4], step: f64, margin: f64) -> [f64; 4] {
        let [left, top, width, height] = rectangle;
        let count = |length: f64| {
            if step > 0.0 {
                ((length / step).ceil() as usize).clamp(1, 256)
            } else {
                1
            }
        };
        let (across, down) = (count(width), count(height));
        let mut low = [f64::INFINITY; 2];
        let mut high = [f64::NEG_INFINITY; 2];
        for row in 0..=down {
            for column in 0..=across {
                let point = [
                    left + width * column as f64 / across as f64,
                    top + height * row as f64 / down as f64,
                ];
                let (moved, _) = self.displacement(point);
                for axis in 0..2 {
                    low[axis] = low[axis].min(point[axis] + moved[axis]);
                    high[axis] = high[axis].max(point[axis] + moved[axis]);
                }
            }
        }
        [
            low[0] - margin,
            low[1] - margin,
            high[0] - low[0] + 2.0 * margin,
            high[1] - low[1] + 2.0 * margin,
        ]
    }

    pub(super) fn validate(&self, track: Option<&PresentationTrack>) -> Result<()> {
        ensure!(
            self.lattice
                .iter()
                .all(|side| (MIN_LATTICE_SIDE..=MAX_LATTICE_SIDE).contains(side)),
            "deformation lattice has too few or too many points along a side"
        );
        let [left, top, width, height] = self.frame;
        let grid = i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL);
        ensure!(
            width > 0
                && height > 0
                && width <= MAX_PRIMITIVE_EXTENT
                && height <= MAX_PRIMITIVE_EXTENT
                && i64::from(left).abs() <= grid
                && i64::from(top).abs() <= grid,
            "deformation frame is empty or exceeds the desktop grid"
        );
        ensure!(
            (MIN_TRACK_STEP_MICROS..=MAX_TRACK_STEP_MICROS).contains(&self.step_micros),
            "deformation steps outside its bounds"
        );
        ensure!(
            !self.frames.is_empty() && self.frames.len() <= MAX_DEFORMATION_FRAMES,
            "deformation holds no lattice or too many"
        );
        let points = self.lattice_points();
        for frame in &self.frames {
            ensure!(
                frame.offsets.len() == points
                    && (frame.shade.is_empty() || frame.shade.len() == points),
                "deformation lattice holds the wrong number of points"
            );
            ensure!(
                frame
                    .offsets
                    .iter()
                    .flatten()
                    .all(|value| i64::from(*value).abs() <= i64::from(MAX_PRIMITIVE_EXTENT)),
                "deformation moves a point past its limit"
            );
            ensure!(
                frame
                    .shade
                    .iter()
                    .all(|shade| shade.unsigned_abs() <= MAX_DEFORMATION_SHADE.unsigned_abs()),
                "deformation shades a point past its limit"
            );
        }
        // May extend up to one step past the track's last sample since lattice steps can be
        // coarser.
        if self.frames.len() > 1 {
            let track = track.ok_or_else(|| {
                anyhow::anyhow!("a changing deformation needs a track to move along")
            })?;
            ensure!(
                self.duration_micros() <= track.duration_micros() + u64::from(self.step_micros),
                "deformation outlasts its track"
            );
        }
        Ok(())
    }
}

/// The cell of a lattice side of `points` points a position `at` along it
/// falls in, and how far across that cell it stands.
fn cell(at: f64, points: usize) -> (isize, f64) {
    let last = points.saturating_sub(2) as f64;
    let index = at.floor().clamp(0.0, last);
    (index as isize, (at - index).clamp(0.0, 1.0))
}

/// The Catmull-Rom curve through `points[1]` and `points[2]`, `t` of the way
/// between them.
fn catmull_rom([p0, p1, p2, p3]: [f64; 4], t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * (2.0 * p1
        + (p2 - p0) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}
