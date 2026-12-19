use super::*;

/// The largest logical desktop coordinate the scene grid can express. A layout
/// reaching past it is refused, so no scene rectangle can ever overflow.
pub const MAX_DESKTOP_COORDINATE: i32 = i32::MAX / SCENE_UNITS_PER_PIXEL;

/// Scene units per logical pixel: sub-pixel grid so elements and cursors land on exact device
/// pixels at any supported render scale via scene_device_pixel and device_pixel_scene_units,
/// preventing blocky scaled shell art.
pub const SCENE_UNITS_PER_PIXEL: i32 = 1024;

/// A scene rectangle in [scene units](SCENE_UNITS_PER_PIXEL), positioned in
/// the desktop's logical coordinate space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl SceneRect {
    /// The whole logical rectangle `rectangle`, on the scene grid. A layout is
    /// bounded by [`MAX_DESKTOP_COORDINATE`], so saturating here only ever
    /// affects a rectangle the broker would refuse anyway.
    #[must_use]
    pub const fn from_logical(rectangle: Rect) -> Self {
        Self {
            x: rectangle.x.saturating_mul(SCENE_UNITS_PER_PIXEL),
            y: rectangle.y.saturating_mul(SCENE_UNITS_PER_PIXEL),
            width: rectangle.width.saturating_mul(SCENE_UNITS_PER_PIXEL),
            height: rectangle.height.saturating_mul(SCENE_UNITS_PER_PIXEL),
        }
    }

    #[must_use]
    pub const fn right(self) -> i64 {
        self.x as i64 + self.width as i64
    }

    #[must_use]
    pub const fn bottom(self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// Whether this rectangle covers a logical desktop point. Pointer
    /// coordinates stay logical, so shell hit testing never needs the grid.
    #[must_use]
    pub fn contains(self, point: Point) -> bool {
        let x = point.x * f64::from(SCENE_UNITS_PER_PIXEL);
        let y = point.y * f64::from(SCENE_UNITS_PER_PIXEL);
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < self.right() as f64
            && y < self.bottom() as f64
    }

    #[must_use]
    pub fn intersects(self, output: Rect) -> bool {
        let left = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
        let top = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
        let right = i64::from(output.right()) * i64::from(SCENE_UNITS_PER_PIXEL);
        let bottom = i64::from(output.bottom()) * i64::from(SCENE_UNITS_PER_PIXEL);
        i64::from(self.x) < right
            && self.right() > left
            && i64::from(self.y) < bottom
            && self.bottom() > top
    }

    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        i64::from(self.x) < other.right()
            && i64::from(other.x) < self.right()
            && i64::from(self.y) < other.bottom()
            && i64::from(other.y) < self.bottom()
    }

    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (i64::from(left) < right && i64::from(top) < bottom).then(|| Self {
            x: left,
            y: top,
            width: (right - i64::from(left)) as i32,
            height: (bottom - i64::from(top)) as i32,
        })
    }

    #[must_use]
    pub fn fits(self, output: Rect) -> bool {
        self.width > 0
            && self.height > 0
            && i64::from(self.x) >= i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL)
            && i64::from(self.y) >= i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL)
            && self.right() <= i64::from(output.right()) * i64::from(SCENE_UNITS_PER_PIXEL)
            && self.bottom() <= i64::from(output.bottom()) * i64::from(SCENE_UNITS_PER_PIXEL)
    }
}

/// Maps a scene coordinate to a device pixel from the same origin at scale_percent. Broker draws
/// every scene element and cursor span through this so device_pixel_scene_units placements land on
/// the exact requested device pixel.
#[must_use]
pub fn scene_device_pixel(units: i64, scale_percent: u32) -> i64 {
    let denominator = 100 * i64::from(SCENE_UNITS_PER_PIXEL);
    // Floor of the half-shifted quotient rounds a negative offset — a cursor
    // span left of its hotspot — the same way it rounds a positive one.
    (units * i64::from(scale_percent) + denominator / 2).div_euclid(denominator)
}

#[must_use]
pub fn device_pixel_scene_units(device: i32, scale_percent: u32) -> i32 {
    let scale = i64::from(scale_percent.max(1));
    let numerator = i64::from(device) * 100 * i64::from(SCENE_UNITS_PER_PIXEL);
    i32::try_from((numerator + scale / 2).div_euclid(scale)).unwrap_or(i32::MAX)
}
