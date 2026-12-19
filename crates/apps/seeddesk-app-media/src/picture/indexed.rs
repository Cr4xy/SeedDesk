//! A fully decoded picture held in operation-private disk storage. EXIF
//! orientation maps reads back into the source raster, avoiding a rotated copy.
use super::scratch::{Raster, Scratch};
use super::{orientation, Format, Limits, Orientation, Unreadable};

const LIMITS: Limits = Limits {
    max_edge: u32::MAX,
    max_pixels: u64::MAX,
};

pub struct Picture {
    raster: Raster,
    orientation: Orientation,
    width: u32,
    height: u32,
}

/// The upright header size, without opening scratch or decoding pixels.
pub fn size(encoded: &[u8]) -> Result<(u32, u32), Unreadable> {
    let (format, width, height) = super::size(encoded)?;
    super::check(width, height, LIMITS)?;
    let orientation = orientation::read(
        &mut std::io::Cursor::new(encoded),
        format,
        encoded.len() as u64,
    );
    let (width, height) = orientation.dimensions(width as i32, height as i32);
    Ok((width as u32, height as u32))
}

impl Picture {
    /// Decode once, sharing the operation's file and bounded cache with all
    /// codec state. Storage failures are returned without a full-RAM fallback.
    pub fn decode(encoded: &[u8]) -> Result<Self, Unreadable> {
        let (format, width, height) = super::size(encoded)?;
        super::check(width, height, LIMITS)?;
        let scratch = Scratch::new()?;
        let raster = match format {
            Format::Png => crate::png::decode_indexed(encoded, LIMITS, &scratch),
            Format::Jpeg => super::jpeg::decode_indexed(encoded, LIMITS, &scratch),
            Format::Gif => super::gif::decode_indexed(encoded, LIMITS, &scratch),
            Format::Bmp => super::bmp::decode_indexed(encoded, LIMITS, &scratch),
            Format::Ico => super::ico::decode_indexed(encoded, LIMITS, &scratch),
            Format::WebP => super::webp::decode_indexed(encoded, LIMITS, &scratch),
        }?;
        scratch.flush()?;
        let orientation = orientation::read(
            &mut std::io::Cursor::new(encoded),
            format,
            encoded.len() as u64,
        );
        Ok(Self::from_raster(raster, orientation))
    }

    fn from_raster(raster: Raster, orientation: Orientation) -> Self {
        let (width, height) = orientation.dimensions(raster.width() as i32, raster.height() as i32);
        Self {
            raster,
            orientation,
            width: width as u32,
            height: height as u32,
        }
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn alpha_luma(&self) -> (u128, u128) {
        self.raster.alpha_luma()
    }

    pub fn pixel(&mut self, x: u32, y: u32) -> Result<u32, Unreadable> {
        self.check_span(y, x, 1)?;
        let inverse = match self.orientation {
            Orientation::Clockwise => Orientation::Counterclockwise,
            Orientation::Counterclockwise => Orientation::Clockwise,
            other => other,
        };
        let (source_x, source_y) =
            inverse.destination(x as i32, y as i32, self.width as i32, self.height as i32);
        self.raster.pixel(source_x as u32, source_y as u32)
    }

    pub fn read_span(&mut self, y: u32, x: u32, output: &mut [u32]) -> Result<(), Unreadable> {
        self.check_span(y, x, output.len())?;
        match self.orientation {
            Orientation::Normal => self.raster.read_span(y, x, output),
            Orientation::MirrorDown => self.raster.read_span(self.height - 1 - y, x, output),
            Orientation::MirrorAcross | Orientation::HalfTurn => {
                let source_y = if self.orientation == Orientation::HalfTurn {
                    self.height - 1 - y
                } else {
                    y
                };
                self.raster
                    .read_span(source_y, self.width - x - output.len() as u32, output)?;
                output.reverse();
                Ok(())
            }
            _ => {
                for (index, pixel) in output.iter_mut().enumerate() {
                    *pixel = self.pixel(x + index as u32, y)?;
                }
                Ok(())
            }
        }
    }

    fn check_span(&self, y: u32, x: u32, count: usize) -> Result<(), Unreadable> {
        if y >= self.height || x > self.width || count > (self.width - x) as usize {
            return Err(Unreadable::Damaged(
                "a decoded picture sample is outside its pixels".to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_orientation_matches_the_existing_pixel_transform() {
        let source = [
            0x00123456, 0xffabcdef, 0x81234567, 0x01ffffff, 0xff000000, 0xabcdef12,
        ];
        for orientation in [
            Orientation::Normal,
            Orientation::MirrorAcross,
            Orientation::HalfTurn,
            Orientation::MirrorDown,
            Orientation::Transpose,
            Orientation::Clockwise,
            Orientation::Transverse,
            Orientation::Counterclockwise,
        ] {
            let scratch = Scratch::for_test();
            let raster = Raster::new(3, 2, 0, &scratch).unwrap();
            raster.write_span(0, 0, &source[..3]).unwrap();
            raster.write_span(1, 0, &source[3..]).unwrap();
            let sums = raster.alpha_luma();
            let mut indexed = Picture::from_raster(raster, orientation);
            let expected = orientation
                .apply(super::super::Picture::new(3, 2, source.to_vec()).unwrap())
                .unwrap();
            assert_eq!(
                (indexed.width(), indexed.height()),
                (expected.width() as u32, expected.height() as u32)
            );
            assert_eq!(indexed.alpha_luma(), sums);
            let mut row = [0; 3];
            for y in 0..indexed.height() {
                for x in 0..indexed.width() {
                    assert_eq!(
                        indexed.pixel(x, y).unwrap(),
                        expected.pixel(x as i32, y as i32)
                    );
                }
                let width = indexed.width() as usize;
                indexed.read_span(y, 0, &mut row[..width]).unwrap();
                assert_eq!(&row[..width], expected.span(y as i32, 0, width as i32));
                indexed.read_span(y, 1, &mut row[..width - 1]).unwrap();
                assert_eq!(&row[..width - 1], expected.span(y as i32, 1, width as i32));
                indexed.read_span(y, indexed.width(), &mut []).unwrap();
            }
            assert!(indexed.pixel(indexed.width(), 0).is_err());
            assert!(indexed.read_span(0, 0, &mut [0; 4]).is_err());
        }
    }

    #[test]
    fn oriented_size_uses_only_header_and_metadata() {
        let mut png =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x03\0\0\0\x02\x08\x06\0\0\0\0\0\0\0".to_vec();
        let exif = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        png.extend_from_slice(&(exif.len() as u32).to_be_bytes());
        png.extend_from_slice(b"eXIf");
        png.extend_from_slice(exif);
        png.extend_from_slice(&[0; 4]);
        assert_eq!(size(&png).unwrap(), (2, 3));
        assert_eq!(size(b"not a picture"), Err(Unreadable::NotAPicture));
    }
}
