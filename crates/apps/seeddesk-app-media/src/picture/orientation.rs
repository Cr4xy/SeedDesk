//! EXIF orientation only. Metadata is inspected with fixed scratch buffers;
//! offsets stay inside their container and no thumbnail or linked IFD is read.
use super::{Format, Picture, Unreadable};
use std::io::{Read, Seek, SeekFrom};

/// The eight lossless camera orientations, applied once when importing pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Normal,
    MirrorAcross,
    HalfTurn,
    MirrorDown,
    Transpose,
    Clockwise,
    Transverse,
    Counterclockwise,
}
impl Orientation {
    fn from_tag(tag: u16) -> Option<Self> {
        Some(match tag {
            1 => Self::Normal,
            2 => Self::MirrorAcross,
            3 => Self::HalfTurn,
            4 => Self::MirrorDown,
            5 => Self::Transpose,
            6 => Self::Clockwise,
            7 => Self::Transverse,
            8 => Self::Counterclockwise,
            _ => return None,
        })
    }
    pub const fn dimensions(self, width: i32, height: i32) -> (i32, i32) {
        match self {
            Self::Transpose | Self::Clockwise | Self::Transverse | Self::Counterclockwise => {
                (height, width)
            }
            _ => (width, height),
        }
    }
    /// Where one source pixel belongs in the oriented picture.
    pub const fn destination(self, x: i32, y: i32, width: i32, height: i32) -> (i32, i32) {
        match self {
            Self::Normal => (x, y),
            Self::MirrorAcross => (width - 1 - x, y),
            Self::HalfTurn => (width - 1 - x, height - 1 - y),
            Self::MirrorDown => (x, height - 1 - y),
            Self::Transpose => (y, x),
            Self::Clockwise => (height - 1 - y, x),
            Self::Transverse => (height - 1 - y, width - 1 - x),
            Self::Counterclockwise => (y, width - 1 - x),
        }
    }
    pub fn apply(self, picture: Picture) -> Result<Picture, Unreadable> {
        if self == Self::Normal {
            return Ok(picture);
        }
        let (width, height) = self.dimensions(picture.width, picture.height);
        let mut pixels = super::canvas(width as u32, height as u32, 0)?;
        for y in 0..picture.height {
            for x in 0..picture.width {
                let (dx, dy) = self.destination(x, y, picture.width, picture.height);
                pixels[dy as usize * width as usize + dx as usize] = picture.pixel(x, y);
            }
        }
        super::finished(width as u32, height as u32, pixels)
    }
}

fn at<const N: usize>(reader: &mut (impl Read + Seek), offset: u64, end: u64) -> Option<[u8; N]> {
    if offset.checked_add(N as u64)? > end {
        return None;
    }
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Invalid or absent orientation metadata does not invalidate decoded pixels.
/// Only IFD0's inline SHORT orientation is meaningful; previews and nested
/// metadata cannot turn the main picture or induce a recursive traversal.
fn tiff(reader: &mut (impl Read + Seek), mut start: u64, end: u64) -> Option<Orientation> {
    if at::<6>(reader, start, end)? == *b"Exif\0\0" {
        start += 6;
    }
    let header = at::<8>(reader, start, end)?;
    let little = match &header[..4] {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let word = |bytes: [u8; 2]| {
        if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let long = |bytes: [u8; 4]| {
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let offset = long(header[4..].try_into().ok()?);
    if offset < 8 {
        return None;
    }
    let directory = start.checked_add(u64::from(offset))?;
    let count = word(at(reader, directory, end)?);
    let entries = directory.checked_add(2)?;
    if entries.checked_add(u64::from(count) * 12)? > end {
        return None;
    }
    for index in 0..u64::from(count) {
        let entry = at::<12>(reader, entries + index * 12, end)?;
        if word(entry[..2].try_into().ok()?) == 0x0112 {
            if word(entry[2..4].try_into().ok()?) != 3 || long(entry[4..8].try_into().ok()?) != 1 {
                return None;
            }
            return Orientation::from_tag(word(entry[8..10].try_into().ok()?));
        }
    }
    None
}

pub(super) fn read(reader: &mut (impl Read + Seek), format: Format, length: u64) -> Orientation {
    find(reader, format, length).unwrap_or_default()
}
fn find(reader: &mut (impl Read + Seek), format: Format, length: u64) -> Option<Orientation> {
    match format {
        Format::Jpeg => {
            let mut offset = 2;
            loop {
                if at::<1>(reader, offset, length)? != [0xff] {
                    return None;
                }
                offset += 1;
                let marker = loop {
                    let marker = at::<1>(reader, offset, length)?[0];
                    offset += 1;
                    if marker != 0xff {
                        break marker;
                    }
                };
                if matches!(marker, 0xda | 0xd9 | 0x00) {
                    return None;
                }
                if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                    continue;
                }
                let count = u64::from(u16::from_be_bytes(at(reader, offset, length)?));
                if count < 2 {
                    return None;
                }
                let end = offset.checked_add(count)?;
                if end > length {
                    return None;
                }
                if marker == 0xe1 && at::<6>(reader, offset + 2, end) == Some(*b"Exif\0\0") {
                    if let Some(orientation) = tiff(reader, offset + 2, end) {
                        return Some(orientation);
                    }
                }
                offset = end;
            }
        }
        Format::Png | Format::WebP => {
            let webp = format == Format::WebP;
            let mut offset = if webp { 12 } else { 8 };
            let end = if webp {
                let size = u64::from(u32::from_le_bytes(at(reader, 4, length)?));
                size.checked_add(8)?.min(length)
            } else {
                length
            };
            while offset < end {
                let chunk = at::<8>(reader, offset, end)?;
                let (name, count) = if webp {
                    (&chunk[..4], u32::from_le_bytes(chunk[4..].try_into().ok()?))
                } else {
                    (&chunk[4..], u32::from_be_bytes(chunk[..4].try_into().ok()?))
                };
                let start = offset.checked_add(8)?;
                let after = start.checked_add(u64::from(count))?;
                if after > end {
                    return None;
                }
                if name == if webp { b"EXIF" } else { b"eXIf" } {
                    return tiff(reader, start, after);
                }
                if !webp && name == b"IEND" {
                    return None;
                }
                offset = after.checked_add(if webp { u64::from(count & 1) } else { 4 })?;
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "orientation_tests.rs"]
mod tests;
