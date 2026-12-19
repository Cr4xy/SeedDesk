//! The source of a large reading. Only sampled pixels enter RAM;
//! the shared reader owns the anonymous disk raster and all codec workspaces.

use seeddesk_app_media::picture::indexed;

use crate::engine::PixelSource;
use crate::picture::{decode_error, validate_size, Matte};

pub struct LargePicture {
    decoded: indexed::Picture,
    matte: Matte,
}

impl LargePicture {
    pub fn decode(encoded: &[u8]) -> Result<Self, String> {
        let decoded = indexed::Picture::decode(encoded).map_err(decode_error)?;
        let (width, height) = (decoded.width(), decoded.height());
        validate_size(width, height)?;
        // The decoder counts final raster pixels as they are emitted. Choosing
        // the matte needs no second full-raster disk pass, and orientation
        // changes no sum.
        let (alpha_sum, luma_sum) = decoded.alpha_luma();
        let matte = Matte::from_sums(u64::from(width) * u64::from(height), alpha_sum, luma_sum);
        Ok(Self { decoded, matte })
    }
}

impl PixelSource for LargePicture {
    fn width(&self) -> u32 {
        self.decoded.width()
    }

    fn height(&self) -> u32 {
        self.decoded.height()
    }

    fn rgb_pixel(&mut self, x: u32, y: u32) -> Result<[u8; 3], String> {
        let pixel = self.decoded.pixel(x, y).map_err(decode_error)?;
        Ok(self.matte.rgb(pixel))
    }
}
