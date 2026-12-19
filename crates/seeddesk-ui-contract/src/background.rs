//! The person's desktop background choice and the owned image it names, as
//! every reader holds them: the desktop, the Settings app and the core's
//! account profile.

use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    #[default]
    Fill,
    Fit,
    Center,
    Tile,
}

impl Placement {
    pub const ALL: [Self; 4] = [Self::Fill, Self::Fit, Self::Center, Self::Tile];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fill => "Fill",
            Self::Fit => "Fit",
            Self::Center => "Center",
            Self::Tile => "Tile",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Background {
    #[default]
    BuiltIn,
    Solid {
        rgb: [u8; 3],
    },
    Image {
        asset: String,
        placement: Placement,
        /// Position within the cropped dimension, from 0 (left/top) to 1000.
        position: [u16; 2],
        /// The backing for transparent images and uncovered fit/center areas.
        backing: [u8; 3],
    },
}

impl Background {
    pub fn validate(&self) -> Result<(), String> {
        if let Self::Image {
            asset, position, ..
        } = self
        {
            if asset.len() != 32
                || !asset
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err(
                    "The saved background image name is invalid. Choose the image again.".into(),
                );
            }
            if position.iter().any(|v| *v > 1000) {
                return Err("The background crop is outside the image.".into());
            }
        }
        Ok(())
    }
}

pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"SDIMAGE1";

/// Owned, normalized straight RGBA. The image importer is the only decoder;
/// readers validate this fixed representation and never reopen the original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Image {
    pub fn validate(&self) -> Result<(), String> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        if self.width == 0
            || self.height == 0
            || self.width > 16384
            || self.height > 16384
            || pixels > MAX_IMAGE_PIXELS
            || pixels * 4 != self.pixels.len() as u64
        {
            return Err("This image is too large or its pixels are incomplete. Choose an image with at most 16 million pixels.".into());
        }
        Ok(())
    }
    pub fn read(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("The saved background image could not be opened: {e}"))?;
        Self::read_pixels(file)
    }
    fn read_pixels(mut file: impl Read) -> Result<Self, String> {
        let mut header = [0; 16];
        file.read_exact(&mut header)
            .map_err(|_| "The saved background image is incomplete.")?;
        if &header[..8] != MAGIC {
            return Err("The saved background image has an unsupported format.".into());
        }
        let width = u32::from_le_bytes(header[8..12].try_into().unwrap());
        let height = u32::from_le_bytes(header[12..16].try_into().unwrap());
        let pixels = u64::from(width) * u64::from(height);
        if width == 0 || height == 0 || width > 16384 || height > 16384 || pixels > MAX_IMAGE_PIXELS
        {
            return Err("The saved background image is too large.".into());
        }
        let length = pixels * 4;
        let mut pixels = Vec::new();
        file.take(length + 1)
            .read_to_end(&mut pixels)
            .map_err(|e| format!("The saved background image could not be read: {e}"))?;
        let image = Self {
            width,
            height,
            pixels,
        };
        image.validate()?;
        Ok(image)
    }
    pub fn write(&self, file: &mut File) -> Result<(), String> {
        self.validate()?;
        file.write_all(MAGIC)
            .and_then(|()| file.write_all(&self.width.to_le_bytes()))
            .and_then(|()| file.write_all(&self.height.to_le_bytes()))
            .and_then(|()| file.write_all(&self.pixels))
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("The background image could not be saved: {e}"))
    }
    /// The same placement calculation serves previews and desktop outputs.
    /// Dimensions are device pixels; center and tile retain the source's
    /// physical pixel size. Crop position has an effect only on overflow.
    pub fn sample(&self, background: &Background, output: [u32; 2], at: [u32; 2]) -> [u8; 4] {
        let Background::Image {
            placement,
            position,
            backing,
            ..
        } = background
        else {
            return [0, 0, 0, 255];
        };
        let [ow, oh] = output.map(f64::from);
        let (iw, ih) = (f64::from(self.width), f64::from(self.height));
        if ow == 0.0 || oh == 0.0 {
            return [backing[0], backing[1], backing[2], 255];
        }
        let scale = match placement {
            Placement::Fill => (ow / iw).max(oh / ih),
            Placement::Fit => (ow / iw).min(oh / ih),
            Placement::Center | Placement::Tile => 1.0,
        };
        let [px, py] = if *placement == Placement::Fill {
            position.map(|v| f64::from(v) / 1000.0)
        } else {
            [0.5, 0.5]
        };
        let [x, y] = at.map(|v| f64::from(v) + 0.5);
        let (sx, sy) = if *placement == Placement::Tile {
            (x % iw, y % ih)
        } else {
            (
                (x - (ow - iw * scale) * px) / scale,
                (y - (oh - ih * scale) * py) / scale,
            )
        };
        if sx < 0.0 || sy < 0.0 || sx >= iw || sy >= ih {
            return [backing[0], backing[1], backing[2], 255];
        }
        let offset = (sy as usize * self.width as usize + sx as usize) * 4;
        let p = &self.pixels[offset..offset + 4];
        let alpha = u32::from(p[3]);
        let composite = |channel: usize| {
            ((u32::from(p[channel]) * alpha + u32::from(backing[channel]) * (255 - alpha) + 127)
                / 255) as u8
        };
        [composite(0), composite(1), composite(2), 255]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture() -> Image {
        Image {
            width: 4,
            height: 2,
            pixels: (0..8).flat_map(|i| [i * 20, 0, 0, 255]).collect(),
        }
    }
    fn choice(placement: Placement, position: [u16; 2]) -> Background {
        Background::Image {
            asset: "0".repeat(32),
            placement,
            position,
            backing: [1, 2, 3],
        }
    }
    #[test]
    fn fill_crops_at_the_chosen_edge_across_aspect_ratios() {
        let image = picture();
        assert_eq!(
            image.sample(&choice(Placement::Fill, [0, 500]), [2, 2], [0, 0])[0],
            0
        );
        assert_eq!(
            image.sample(&choice(Placement::Fill, [1000, 500]), [2, 2], [0, 0])[0],
            40
        );
        assert_eq!(
            image.sample(&choice(Placement::Fill, [500, 500]), [8, 4], [0, 0])[0],
            0
        );
    }
    #[test]
    fn fit_center_tile_and_transparency_have_distinct_placement() {
        let image = picture();
        assert_eq!(
            image.sample(&choice(Placement::Fit, [500; 2]), [4, 4], [0, 0]),
            [1, 2, 3, 255]
        );
        assert_eq!(
            image.sample(&choice(Placement::Center, [500; 2]), [8, 4], [2, 1])[0],
            0
        );
        assert_eq!(
            image.sample(&choice(Placement::Tile, [500; 2]), [8, 4], [5, 2])[0],
            20
        );
        let mut translucent = picture();
        translucent.pixels[3] = 0;
        assert_eq!(
            translucent.sample(&choice(Placement::Tile, [500; 2]), [8, 4], [0, 0]),
            [1, 2, 3, 255]
        );
    }
    #[test]
    fn corrupt_dimensions_and_trailing_pixels_are_rejected_before_allocation() {
        for (width, height) in [(u32::MAX, u32::MAX), (0, 1), (16385, 1)] {
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(&width.to_le_bytes());
            bytes.extend_from_slice(&height.to_le_bytes());
            assert!(Image::read_pixels(std::io::Cursor::new(bytes)).is_err());
        }
        for extra in [0, 3, 5] {
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            bytes.extend(vec![255; extra]);
            assert!(Image::read_pixels(std::io::Cursor::new(bytes)).is_err());
        }
    }
}
