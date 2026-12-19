//! One colour a theme names, the way a person writes it down.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Straight sRGB colour (#rrggbb or #rrggbbaa in theme files), converting to premultiplied() for
/// scene compositing and argb() for app crates.
/// from_premultiplied() round-trips back through premultiplied() bit-exact so migrated surface
/// colours never shift by a channel step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    rgba: [u8; 4],
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    /// Opaque black: what a display shows while it is asked to be off, which
    /// no theme chooses.
    pub const BLACK: Self = Self::rgb(0, 0, 0);

    #[must_use]
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self::rgba(red, green, blue, 255)
    }

    #[must_use]
    pub const fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            rgba: [red, green, blue, alpha],
        }
    }

    /// Recovers straight channels from premultiplied RGBA; nearest-step unassociation round-trips
    /// bit-exact through premultiplied() because its rounding error is <0.5 step for alpha < 255.
    #[must_use]
    pub const fn from_premultiplied(premultiplied: [u8; 4]) -> Self {
        let alpha = premultiplied[3];
        if alpha == 0 {
            return Self::TRANSPARENT;
        }
        Self::rgba(
            unassociated(premultiplied[0], alpha),
            unassociated(premultiplied[1], alpha),
            unassociated(premultiplied[2], alpha),
            alpha,
        )
    }

    #[must_use]
    pub const fn from_rgb_array([red, green, blue]: [u8; 3]) -> Self {
        Self::rgb(red, green, blue)
    }

    #[must_use]
    pub const fn from_rgba_array([red, green, blue, alpha]: [u8; 4]) -> Self {
        Self::rgba(red, green, blue, alpha)
    }

    #[must_use]
    pub fn over(self, ground: [u8; 3]) -> [u8; 3] {
        let alpha = u32::from(self.alpha());
        let mut shown = [0_u8; 3];
        for (index, channel) in shown.iter_mut().enumerate() {
            let top = u32::from(self.rgba[index]);
            let bottom = u32::from(ground[index]);
            *channel = ((top * alpha + bottom * (255 - alpha) + 127) / 255) as u8;
        }
        shown
    }

    #[must_use]
    pub fn standing_on(self, under: Option<Self>, scheme: super::Scheme) -> [u8; 3] {
        let backdrop = match scheme {
            super::Scheme::Dark => [0; 3],
            super::Scheme::Light => [255; 3],
        };
        let under = under.map_or(backdrop, |under| under.over(backdrop));
        self.over(under)
    }

    #[must_use]
    pub const fn from_argb(argb: u32) -> Self {
        let [alpha, red, green, blue] = argb.to_be_bytes();
        Self::rgba(red, green, blue, alpha)
    }

    #[must_use]
    pub const fn to_rgba(self) -> [u8; 4] {
        self.rgba
    }

    #[must_use]
    pub const fn rgb_channels(self) -> [u8; 3] {
        [self.rgba[0], self.rgba[1], self.rgba[2]]
    }

    #[must_use]
    pub const fn alpha(self) -> u8 {
        self.rgba[3]
    }

    #[must_use]
    pub const fn with_alpha(self, alpha: u8) -> Self {
        Self::rgba(self.rgba[0], self.rgba[1], self.rgba[2], alpha)
    }

    #[must_use]
    pub const fn argb(self) -> u32 {
        u32::from_be_bytes([self.rgba[3], self.rgba[0], self.rgba[1], self.rgba[2]])
    }

    /// The premultiplied RGBA a compositor blends, which is what the desktop
    /// hands the broker.
    #[must_use]
    pub const fn premultiplied(self) -> [u8; 4] {
        let alpha = self.rgba[3];
        if alpha == 255 {
            return self.rgba;
        }
        [
            associated(self.rgba[0], alpha),
            associated(self.rgba[1], alpha),
            associated(self.rgba[2], alpha),
            alpha,
        ]
    }

    /// How the colour is written down: `#rrggbb`, with the opacity's two
    /// digits after it only when it is see-through.
    #[must_use]
    pub fn hex(self) -> String {
        let [red, green, blue, alpha] = self.rgba;
        if alpha == 255 {
            format!("#{red:02x}{green:02x}{blue:02x}")
        } else {
            format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}")
        }
    }

    pub fn parse(written: &str) -> Result<Self, String> {
        let refuse = || {
            format!(
                "{written:?} is not a colour; write one as #rrggbb, or #rrggbbaa when it is see-through"
            )
        };
        let digits = written.strip_prefix('#').ok_or_else(refuse)?;
        if !matches!(digits.len(), 6 | 8) || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(refuse());
        }
        let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).map_err(|_| refuse());
        let alpha = if digits.len() == 8 { channel(6)? } else { 255 };
        Ok(Self::rgba(channel(0)?, channel(2)?, channel(4)?, alpha))
    }
}

const fn unassociated(channel: u8, alpha: u8) -> u8 {
    let value = (channel as u32 * 255 + alpha as u32 / 2) / alpha as u32;
    if value > 255 {
        255
    } else {
        value as u8
    }
}

/// One channel scaled by its opacity, rounded the way every SeedDesk surface
/// has always premultiplied an interface colour.
const fn associated(channel: u8, alpha: u8) -> u8 {
    ((channel as u16 * alpha as u16 + 127) / 255) as u8
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = String::deserialize(deserializer)?;
        Self::parse(&written).map_err(serde::de::Error::custom)
    }
}
