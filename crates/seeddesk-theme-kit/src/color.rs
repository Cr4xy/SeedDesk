//! Colour.

use crate::math::{cbrt, clamp01, finite, floor, lerp, powf};

pub use seeddesk_theme_sdk::{pack_rgba_u32, unpack_rgba_u32};

/// A straight-alpha sRGB colour with channels from 0 to 1, as the host's
/// emitters take it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

/// One sRGB channel as linear light.
#[must_use]
pub fn srgb_to_linear(channel: f32) -> f32 {
    let channel = clamp01(channel);
    if channel <= 0.040_45 {
        channel / 12.92
    } else {
        powf((channel + 0.055) / 1.055, 2.4)
    }
}

/// Linear light as an sRGB channel.
#[must_use]
pub fn linear_to_srgb(light: f32) -> f32 {
    let light = clamp01(light);
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        clamp01(1.055 * powf(light, 1.0 / 2.4) - 0.055)
    }
}

impl Rgba {
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);

    /// A colour whose channels are clamped into 0 to 1.
    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: clamp01(r),
            g: clamp01(g),
            b: clamp01(b),
            a: clamp01(a),
        }
    }

    /// Reads `0xRRGGBBAA`.
    #[must_use]
    pub fn from_u32(rgba: u32) -> Self {
        Self::from_array(unpack_rgba_u32(rgba))
    }

    /// Packs as `0xRRGGBBAA`.
    #[must_use]
    pub const fn to_u32(self) -> u32 {
        pack_rgba_u32(self.to_array())
    }

    #[must_use]
    pub const fn from_array([r, g, b, a]: [f32; 4]) -> Self {
        Self::new(r, g, b, a)
    }

    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// The same colour, this opaque.
    #[must_use]
    pub const fn with_alpha(self, a: f32) -> Self {
        Self::new(self.r, self.g, self.b, a)
    }

    /// Red, green and blue as linear light.
    #[must_use]
    pub fn to_linear(self) -> [f32; 3] {
        [self.r, self.g, self.b].map(srgb_to_linear)
    }

    #[must_use]
    pub fn from_linear(light: [f32; 3], a: f32) -> Self {
        let [r, g, b] = light.map(linear_to_srgb);
        Self::new(r, g, b, a)
    }

    /// Mixes as light mixes: for glows and gradients of light.
    #[must_use]
    pub fn mix_light(self, other: Self, t: f32) -> Self {
        let t = clamp01(t);
        let (from, to) = (self.to_linear(), other.to_linear());
        let light = [0, 1, 2].map(|i| lerp(from[i], to[i], t));
        Self::from_linear(light, lerp(self.a, other.a, t))
    }

    /// Mixes so that equal steps look equal, in Björn Ottosson's Oklab: for
    /// palettes and gradients of paint.
    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = clamp01(t);
        let (from, to) = (oklab(self), oklab(other));
        let mixed = [0, 1, 2].map(|i| lerp(from[i], to[i], t));
        from_oklab(mixed, lerp(self.a, other.a, t))
    }

    /// Towards white, keeping the opacity.
    #[must_use]
    pub fn tint(self, amount: f32) -> Self {
        self.mix(Self::WHITE.with_alpha(self.a), amount)
    }

    /// Towards black, keeping the opacity.
    #[must_use]
    pub fn shade(self, amount: f32) -> Self {
        self.mix(Self::BLACK.with_alpha(self.a), amount)
    }

    /// Relative luminance as WCAG 2 defines it, from 0 for black to 1 for
    /// white. Opacity does not count.
    #[must_use]
    pub fn luminance(self) -> f32 {
        let [r, g, b] = self.to_linear();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// This colour as it looks on an opaque `background`, blended as the host
    /// blends.
    #[must_use]
    pub fn over(self, background: Self) -> Self {
        let [r, g, b] = [
            (background.r, self.r),
            (background.g, self.g),
            (background.b, self.b),
        ]
        .map(|(under, over)| lerp(under, over, self.a));
        Self::new(r, g, b, 1.0)
    }

    /// The WCAG 2 contrast ratio of two opaque colours, from 1 to 21. AA asks
    /// for 4.5 for text and 3 for large text and controls. Put a translucent
    /// colour [`over`](Self::over) its background first.
    #[must_use]
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// From hue in turns (any number; 0 and 1 are red), saturation and
    /// lightness.
    #[must_use]
    pub fn from_hsl(h: f32, s: f32, l: f32, a: f32) -> Self {
        let l = clamp01(l);
        let reach = clamp01(s) * l.min(1.0 - l);
        Self::from_hue(h, l - reach, l + reach, a)
    }

    /// From hue in turns, saturation and value.
    #[must_use]
    pub fn from_hsv(h: f32, s: f32, v: f32, a: f32) -> Self {
        let v = clamp01(v);
        Self::from_hue(h, v * (1.0 - clamp01(s)), v, a)
    }

    /// Hue in turns, saturation and lightness.
    #[must_use]
    pub fn to_hsl(self) -> [f32; 3] {
        let (h, low, high) = self.hue();
        let l = (low + high) * 0.5;
        let reach = l.min(1.0 - l);
        let s = if reach > 0.0 { (high - l) / reach } else { 0.0 };
        [h, clamp01(s), l]
    }

    /// Hue in turns, saturation and value.
    #[must_use]
    pub fn to_hsv(self) -> [f32; 3] {
        let (h, low, high) = self.hue();
        let s = if high > 0.0 { 1.0 - low / high } else { 0.0 };
        [h, clamp01(s), high]
    }

    /// The colour of this hue whose weakest channel is `low` and strongest
    /// `high`.
    fn from_hue(h: f32, low: f32, high: f32, a: f32) -> Self {
        let turn = finite(h);
        let sixth = (turn - floor(turn)) * 6.0;
        let channel = |offset: f32| {
            let at = (sixth + offset) % 6.0;
            lerp(low, high, clamp01((at - 3.0).abs() - 1.0))
        };
        Self::new(channel(0.0), channel(4.0), channel(2.0), a)
    }

    /// The hue in turns, and the weakest and the strongest channel.
    fn hue(self) -> (f32, f32, f32) {
        let [r, g, b] = [self.r, self.g, self.b].map(clamp01);
        let (low, high) = (r.min(g).min(b), r.max(g).max(b));
        let span = high - low;
        let sixth = if span <= 0.0 {
            0.0
        } else if high == r {
            (g - b) / span
        } else if high == g {
            (b - r) / span + 2.0
        } else {
            (r - g) / span + 4.0
        };
        let turn = sixth / 6.0;
        (if turn < 0.0 { turn + 1.0 } else { turn }, low, high)
    }
}

impl From<Rgba> for [f32; 4] {
    fn from(color: Rgba) -> Self {
        color.to_array()
    }
}

fn times(matrix: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn oklab(color: Rgba) -> [f32; 3] {
    let cones = times(
        [
            [0.412_221_47, 0.536_332_55, 0.051_445_995],
            [0.211_903_5, 0.680_699_5, 0.107_396_96],
            [0.088_302_46, 0.281_718_85, 0.629_978_7],
        ],
        color.to_linear(),
    );
    times(
        [
            [0.210_454_26, 0.793_617_8, -0.004_072_047],
            [1.977_998_5, -2.428_592_2, 0.450_593_7],
            [0.025_904_037, 0.782_771_77, -0.808_675_77],
        ],
        cones.map(cbrt),
    )
}

fn from_oklab(lab: [f32; 3], a: f32) -> Rgba {
    let roots = times(
        [
            [1.0, 0.396_337_78, 0.215_803_76],
            [1.0, -0.105_561_346, -0.063_854_17],
            [1.0, -0.089_484_18, -1.291_485_5],
        ],
        lab,
    );
    let light = times(
        [
            [4.076_741_7, -3.307_711_6, 0.230_969_94],
            [-1.268_438, 2.609_757_4, -0.341_319_38],
            [-0.004_196_086_3, -0.703_418_6, 1.707_614_7],
        ],
        roots.map(|root| root * root * root),
    );
    Rgba::from_linear(light, a)
}
