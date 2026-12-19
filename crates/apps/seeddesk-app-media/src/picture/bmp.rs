//! Custom BMP/DIB decoder matching `image` 0.25 quirks: 32-bit fourth byte is alpha only with an
//! explicit mask (many writers leave it 0 on opaque images), out-of-range palette indices and
//! unwritten RLE pixels become black, and JPEG/PNG-wrapped BMPs are omitted.
//! Also provides `decode_dib` for `super::ico` (no file header, trailing transparency mask).

use super::scratch::{Raster, Scratch};
use super::{argb, canvas, check, finished, Limits, Picture, Unreadable};

/// How long the file header in front of a bitmap's own header is: the
/// signature, the file's length, two reserved words and where the pixels
/// start.
const FILE_HEADER: usize = 14;

/// How many of a file's first bytes [`looks_like`] asks: the file header and
/// the length of the bitmap's own header behind it.
pub(super) const LOOKS_LIKE_BYTES: usize = FILE_HEADER + 4;

/// BITMAPCOREHEADER, the header of OS/2's first bitmaps and of Windows 2's:
/// sixteen-bit sizes, and palette entries of three bytes rather than four.
const CORE_HEADER: u32 = 12;

/// BITMAPINFOHEADER, and the versions that grew it by colour masks, an alpha
/// mask, a colour space and a colour profile.
const INFO_HEADERS: [u32; 5] = [40, 52, 56, 108, 124];

/// The two lengths of OS/2 2.x's header. A file with one is a bitmap, so it
/// is recognised as one, but `image` never read it and nothing here does.
const OS2_HEADERS: [u32; 2] = [16, 64];

/// What a pixel the file gives no colour is: black, as `image` read it.
const BLACK: u32 = argb(0, 0, 0, 255);

/// Checks `BM` signature, a known DIB header length, and pixel offset >= header end; `BM` alone
/// matches plain text, whereas the 4-byte header size distinguishes BMPs.
/// Reads only the first 18 bytes so a 64-byte prefix suffices, leaving full validation to `decode`.
pub fn looks_like(bytes: &[u8]) -> bool {
    let (Some(pixels_at), Some(header)) = (u32_at(bytes, 10), u32_at(bytes, FILE_HEADER)) else {
        return false;
    };
    bytes.starts_with(b"BM")
        && (header == CORE_HEADER
            || INFO_HEADERS.contains(&header)
            || OS2_HEADERS.contains(&header))
        && u64::from(pixels_at) >= FILE_HEADER as u64 + u64::from(header)
}

/// Reads a bitmap file's dimensions from its header without decoding pixels.
pub fn size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    let layout = Layout::of_file(bytes)?;
    Ok((layout.width, layout.height))
}

pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    let layout = Layout::of_file(bytes)?;
    let (pixels, _) = layout.pixels(bytes, limits)?;
    finished(layout.width, layout.height, pixels)
}

/// Reads a bitmap into operation-private storage, keeping only a bounded
/// stretch of decoded pixels in memory.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &Scratch,
) -> Result<Raster, Unreadable> {
    let layout = Layout::of_file(bytes)?;
    let (pixels, _) = layout.indexed_pixels(bytes, limits, scratch)?;
    Ok(pixels)
}

/// A bitmap kept without a file header — what Windows calls a
/// device-independent bitmap — read into pixels.
pub(crate) struct Dib {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Row by row from the top left, as a [`Picture`] holds them.
    pub(crate) pixels: Vec<u32>,
    /// Where the bytes of the pixels ended, counted from the start of the
    /// header: what an icon keeps after them is its transparency mask.
    pub(crate) end: usize,
}

/// Reads a headerless DIB's dimensions; with `icon = true`, halves the stated height because ICO
/// headers count both colour and mask rows.
pub(crate) fn dib_size(dib: &[u8], icon: bool) -> Result<(u32, u32), Unreadable> {
    let layout = Layout::read(dib, 0, None, icon)?;
    Ok((layout.width, layout.height))
}

/// Decodes a headerless DIB (`super::ico` passes `icon = true`).
/// With `icon = true`, stated height includes the trailing mask (halved here, mask unread), 32-bit
/// fourth byte is alpha, and unwritten RLE pixels stay transparent instead of black.
pub(crate) fn decode_dib(dib: &[u8], icon: bool, limits: Limits) -> Result<Dib, Unreadable> {
    let layout = Layout::read(dib, 0, None, icon)?;
    let (pixels, end) = layout.pixels(dib, limits)?;
    Ok(Dib {
        width: layout.width,
        height: layout.height,
        pixels,
        end,
    })
}

pub(crate) fn decode_dib_indexed(
    dib: &[u8],
    icon: bool,
    limits: Limits,
    scratch: &Scratch,
) -> Result<(Raster, usize), Unreadable> {
    Layout::read(dib, 0, None, icon)?.indexed_pixels(dib, limits, scratch)
}

struct Layout {
    width: u32,
    /// Rows of colour: for an icon, half the stated height.
    height: u32,
    top_down: bool,
    depth: u16,
    coding: Coding,
    icon: bool,
    palette_at: usize,
    colours: usize,
    entry: usize,
    pixels_at: usize,
}

enum Coding {
    /// Palette indices of `depth` bits, packed from each byte's high bit down.
    Indexed,
    /// Colours of `depth` bits, taken apart by masks, whose tables are
    /// large enough to keep apart from the layout.
    Packed(Box<Masks>),
    Runs8,
    Runs4,
}

impl Layout {
    fn of_file(bytes: &[u8]) -> Result<Self, Unreadable> {
        if !looks_like(bytes) {
            return Err(Unreadable::NotAPicture);
        }
        let pixels_at = u32_at(bytes, 10).ok_or(Unreadable::NotAPicture)?;
        Self::read(bytes, FILE_HEADER, Some(widen(pixels_at)), false)
    }

    /// Reads the header that starts at `start`. The pixels start at
    /// `pixels_at` when a file header said where, and right behind the
    /// palette otherwise.
    fn read(
        bytes: &[u8],
        start: usize,
        pixels_at: Option<usize>,
        icon: bool,
    ) -> Result<Self, Unreadable> {
        let length = u32_at(bytes, start).ok_or(Unreadable::Truncated)?;
        if OS2_HEADERS.contains(&length) {
            return Err(Unreadable::Unsupported(
                "an OS/2 2.x bitmap header".to_owned(),
            ));
        }
        if length != CORE_HEADER && !INFO_HEADERS.contains(&length) {
            return Err(Unreadable::Damaged(format!(
                "its header is {length} bytes long, which no bitmap header is"
            )));
        }
        let header_end = start.saturating_add(widen(length));
        let header = bytes.get(start..header_end).ok_or(Unreadable::Truncated)?;
        // Every field read below lies inside the header just taken.
        let half = |offset: usize| u16_at(header, offset).unwrap_or(0);
        let word = |offset: usize| u32_at(header, offset).unwrap_or(0);
        let signed = |offset: usize| i64::from(i32::from_le_bytes(word(offset).to_le_bytes()));
        let core = length == CORE_HEADER;
        let (width, stated_height, planes, depth, compression, colours_used) = if core {
            let (width, height) = (i64::from(half(4)), i64::from(half(6)));
            (width, height, half(8), half(10), 0, 0)
        } else {
            (signed(4), signed(8), half(12), half(14), word(16), word(32))
        };

        if planes != 1 {
            return Err(Unreadable::Damaged(format!(
                "it says its pixels lie in {planes} planes rather than one"
            )));
        }
        if width < 0 {
            return Err(Unreadable::Damaged("it gives a negative width".to_owned()));
        }
        // A negative height is the format's way of saying the rows are
        // stored from the top down.
        let top_down = stated_height < 0;
        let mut height = stated_height.unsigned_abs();
        if icon {
            height /= 2;
        }
        let width = u32::try_from(width).unwrap_or(u32::MAX);
        let height = u32::try_from(height).unwrap_or(u32::MAX);
        if top_down && !matches!(compression, 0 | 3 | 6) {
            return Err(Unreadable::Damaged(
                "it is stored top down and compressed, which a bitmap cannot be".to_owned(),
            ));
        }

        let mask = |offset: usize| {
            u32_at(bytes, start.saturating_add(offset)).ok_or(Unreadable::Truncated)
        };
        let coding = match (compression, depth) {
            (0, 1 | 2 | 4 | 8) => Coding::Indexed,
            (0, 16) => Coding::Packed(Box::new(Masks::new([0x7c00, 0x03e0, 0x001f, 0], depth)?)),
            (0, 24) => Coding::Packed(Box::new(Masks::new([0xff_0000, 0xff00, 0xff, 0], depth)?)),
            (0, 32) => {
                let alpha = if icon { 0xff00_0000 } else { 0 }; // theme-ratchet: content
                Coding::Packed(Box::new(Masks::new(
                    [0xff_0000, 0xff00, 0xff, alpha],
                    depth,
                )?))
            }
            (1, 8) => Coding::Runs8,
            (2, 4) => Coding::Runs4,
            // BI_BITFIELDS (3) and BI_ALPHABITFIELDS (6): masks sit right after byte 40 (inside
            // longer headers or trailing a 40-byte header); alpha mask is present when `length >=
            // 56` or `compression == 6`.
            (3 | 6, 16 | 32) => {
                let alpha = if length >= 56 || compression == 6 {
                    mask(52)?
                } else {
                    0
                };
                Coding::Packed(Box::new(Masks::new(
                    [mask(40)?, mask(44)?, mask(48)?, alpha],
                    depth,
                )?))
            }
            (4, _) => return Err(Unreadable::Unsupported("JPEG compression".to_owned())),
            (5, _) => return Err(Unreadable::Unsupported("PNG compression".to_owned())),
            (11..=13, _) => return Err(Unreadable::Unsupported("CMYK colour".to_owned())),
            (0, 64) => {
                return Err(Unreadable::Unsupported(
                    "sixty-four bits a pixel".to_owned(),
                ))
            }
            (0..=3 | 6, _) => {
                return Err(Unreadable::Damaged(format!(
                    "it says a pixel takes {depth} bits, which its coding does not allow"
                )))
            }
            _ => {
                return Err(Unreadable::Damaged(
                    "it names a compression no bitmap has".to_owned(),
                ))
            }
        };

        // Match `image` crate quirk: v4/v5 bitfield headers still skip 12 bytes of trailing masks.
        let masks_after = match (compression, length) {
            (3, 40 | 108 | 124) | (6, 108 | 124) => 12,
            (6, 40) => 16,
            (6, 52) => 4,
            _ => 0,
        };
        let colours = match coding {
            Coding::Indexed | Coding::Runs8 | Coding::Runs4 => {
                let most = 1_u32 << depth;
                match colours_used {
                    0 => most,
                    used if used <= most => used,
                    _ => {
                        return Err(Unreadable::Damaged(
                            "its palette has more colours than its pixels can name".to_owned(),
                        ))
                    }
                }
            }
            Coding::Packed(_) => 0,
        };
        let colours = widen(colours);
        let entry = if core { 3 } else { 4 };
        let palette_at = header_end.saturating_add(masks_after);
        Ok(Self {
            width,
            height,
            top_down,
            depth,
            coding,
            icon,
            palette_at,
            colours,
            entry,
            pixels_at: pixels_at.unwrap_or(palette_at.saturating_add(colours * entry)),
        })
    }

    fn pixels(&self, bytes: &[u8], limits: Limits) -> Result<(Vec<u32>, usize), Unreadable> {
        check(self.width, self.height, limits)?;
        let palette = self.palette(bytes)?;
        match &self.coding {
            Coding::Indexed => {
                let depth = usize::from(self.depth);
                self.rows(bytes, |row, line| indexed(row, depth, &palette, line))
            }
            Coding::Packed(masks) => {
                let bytes_per_pixel = usize::from(self.depth / 8);
                self.rows(bytes, |row, line| packed(row, bytes_per_pixel, masks, line))
            }
            Coding::Runs8 => self.runs(bytes, &palette, false),
            Coding::Runs4 => self.runs(bytes, &palette, true),
        }
    }

    fn indexed_pixels(
        &self,
        bytes: &[u8],
        limits: Limits,
        scratch: &Scratch,
    ) -> Result<(Raster, usize), Unreadable> {
        check(self.width, self.height, limits)?;
        let palette = self.palette(bytes)?;
        if matches!(self.coding, Coding::Runs8 | Coding::Runs4) {
            let fill = if self.icon { 0 } else { BLACK };
            let pixels = Raster::new(self.width, self.height, fill, scratch)?;
            let end = self.walk_runs(
                bytes,
                &palette,
                matches!(self.coding, Coding::Runs4),
                |x, y, colour| pixels.set_pixel(x as u32, y as u32, colour),
            )?;
            return Ok((pixels, end));
        }

        let (stored, stride, end) = self.stored_rows(bytes)?;
        let pixels = Raster::new(self.width, self.height, 0, scratch)?;
        let mut line = [0; 1_024];
        for (row_number, row) in stored.chunks_exact(stride).enumerate() {
            let row_number = row_number as u32;
            let y = if self.top_down {
                row_number
            } else {
                self.height - 1 - row_number
            };
            for x in (0..self.width).step_by(line.len()) {
                let count = (self.width - x).min(line.len() as u32) as usize;
                let start = x as usize * usize::from(self.depth) / 8;
                let line = &mut line[..count];
                match &self.coding {
                    Coding::Indexed => {
                        indexed(&row[start..], usize::from(self.depth), &palette, line);
                    }
                    Coding::Packed(masks) => {
                        packed(&row[start..], usize::from(self.depth / 8), masks, line);
                    }
                    Coding::Runs8 | Coding::Runs4 => unreachable!(),
                }
                pixels.write_span(y, x, line)?;
            }
        }
        Ok((pixels, end))
    }

    fn palette(&self, bytes: &[u8]) -> Result<[u32; 256], Unreadable> {
        let mut palette = [BLACK; 256];
        // A picture of colours has no palette, and nothing need be where one
        // would start.
        if self.colours == 0 {
            return Ok(palette);
        }
        let end = self.palette_at.saturating_add(self.colours * self.entry);
        let table = bytes
            .get(self.palette_at..end)
            .ok_or(Unreadable::Truncated)?;
        for (colour, stored) in palette.iter_mut().zip(table.chunks_exact(self.entry)) {
            if let [blue, green, red, ..] = stored {
                *colour = argb(*red, *green, *blue, 255);
            }
        }
        Ok(palette)
    }

    /// Reads rows stored one after another, each padded to four bytes, and
    /// hands each to `read` with the line of the picture it fills.
    fn rows(
        &self,
        bytes: &[u8],
        mut read: impl FnMut(&[u8], &mut [u32]),
    ) -> Result<(Vec<u32>, usize), Unreadable> {
        let (stored, stride, end) = self.stored_rows(bytes)?;
        let width = usize::try_from(self.width).map_err(|_| Unreadable::OutOfMemory)?;
        let mut pixels = canvas(self.width, self.height, 0)?;
        let rows = stored.chunks_exact(stride);
        let lines = pixels.chunks_exact_mut(width);
        if self.top_down {
            rows.zip(lines).for_each(|(row, line)| read(row, line));
        } else {
            rows.zip(lines.rev())
                .for_each(|(row, line)| read(row, line));
        }
        Ok((pixels, end))
    }

    fn stored_rows<'a>(&self, bytes: &'a [u8]) -> Result<(&'a [u8], usize, usize), Unreadable> {
        let stride = (u64::from(self.depth) * u64::from(self.width)).div_ceil(32) * 4;
        let end = stride
            .checked_mul(u64::from(self.height))
            .and_then(|length| u64::try_from(self.pixels_at).ok()?.checked_add(length))
            .and_then(|end| usize::try_from(end).ok())
            .ok_or(Unreadable::Truncated)?;
        let stored = bytes
            .get(self.pixels_at..end)
            .ok_or(Unreadable::Truncated)?;
        let stride = usize::try_from(stride)
            .ok()
            .filter(|stride| *stride > 0)
            .ok_or(Unreadable::Truncated)?;
        Ok((stored, stride, end))
    }

    /// 8-bit RLE runs clip at row end (ImageMagick quirk, matching `image`); 4-bit runs and jumps
    /// past row error.
    fn runs(
        &self,
        bytes: &[u8],
        palette: &[u32; 256],
        nibbles: bool,
    ) -> Result<(Vec<u32>, usize), Unreadable> {
        let width = usize::try_from(self.width).map_err(|_| Unreadable::OutOfMemory)?;
        let unwritten = if self.icon { 0 } else { BLACK };
        let mut pixels = canvas(self.width, self.height, unwritten)?;
        let end = self.walk_runs(bytes, palette, nibbles, |x, y, colour| {
            pixels[y * width + x] = colour;
            Ok(())
        })?;
        Ok((pixels, end))
    }

    fn walk_runs(
        &self,
        bytes: &[u8],
        palette: &[u32; 256],
        nibbles: bool,
        mut paint: impl FnMut(usize, usize, u32) -> Result<(), Unreadable>,
    ) -> Result<usize, Unreadable> {
        let width = usize::try_from(self.width).map_err(|_| Unreadable::OutOfMemory)?;
        let height = usize::try_from(self.height).map_err(|_| Unreadable::OutOfMemory)?;
        let byte = |at: usize| bytes.get(at).copied().ok_or(Unreadable::Truncated);
        let past_row = || Unreadable::Damaged("its runs go past the end of a row".to_owned());
        // `x` may pass the width, after an eight-bit run that was cut short.
        let (mut at, mut x, mut row) = (self.pixels_at, 0_usize, 0_usize);
        while row < height {
            let (first, second) = (byte(at)?, byte(at.saturating_add(1))?);
            at = at.saturating_add(2);
            let y = height - 1 - row;
            match (first, second) {
                // The end of a row.
                (0, 0) => {
                    row += 1;
                    x = 0;
                }
                // The end of the picture.
                (0, 1) => return Ok(at),
                // A jump: so many pixels right, and so many rows up.
                (0, 2) => {
                    let right = usize::from(byte(at)?);
                    let up = usize::from(byte(at.saturating_add(1))?);
                    at = at.saturating_add(2);
                    let from = if up == 0 { x.min(width) } else { x };
                    row += up;
                    if row >= height {
                        return Err(Unreadable::Damaged(
                            "its runs jump past the top of the picture".to_owned(),
                        ));
                    }
                    if from.saturating_add(right) > width {
                        return Err(past_row());
                    }
                    x = x.saturating_add(right);
                }
                // A stretch of `count` indices, padded to a whole number of
                // sixteen-bit words.
                (0, count) => {
                    let count = usize::from(count);
                    let stored = if nibbles { count.div_ceil(2) } else { count };
                    let padded = stored + stored % 2;
                    let stretch = bytes
                        .get(at..at.saturating_add(padded))
                        .ok_or(Unreadable::Truncated)?;
                    at = at.saturating_add(padded);
                    let from = x.min(width);
                    if from + count > width {
                        return Err(past_row());
                    }
                    for step in 0..count {
                        let index = if nibbles {
                            nibble(stretch, step)
                        } else {
                            stretch.get(step).copied().unwrap_or(0)
                        };
                        paint(from + step, y, palette[usize::from(index)])?;
                    }
                    x = x.saturating_add(count);
                }
                // A run of `count` pixels of one index, or of two alternating
                // ones in a four-bit picture.
                (count, index) => {
                    let count = usize::from(count);
                    let from = x.min(width);
                    let to = if nibbles {
                        if from + count > width {
                            return Err(past_row());
                        }
                        from + count
                    } else {
                        (from + count).min(width)
                    };
                    for (step, column) in (from..to).enumerate() {
                        let index = match (nibbles, step % 2) {
                            (false, _) => index,
                            (true, 0) => index >> 4,
                            (true, _) => index & 0x0f,
                        };
                        paint(column, y, palette[usize::from(index)])?;
                    }
                    x = x.saturating_add(count);
                }
            }
        }
        Ok(at)
    }
}

fn indexed(row: &[u8], depth: usize, palette: &[u32; 256], line: &mut [u32]) {
    let mask = (1_u32 << depth) - 1;
    for (x, pixel) in line.iter_mut().enumerate() {
        let bit = x * depth;
        let byte = u32::from(row.get(bit / 8).copied().unwrap_or(0));
        let index = (byte >> (8 - depth - bit % 8)) & mask;
        *pixel = palette[index as usize];
    }
}

fn packed(row: &[u8], bytes_per_pixel: usize, masks: &Masks, line: &mut [u32]) {
    for (pixel, stored) in line.iter_mut().zip(row.chunks_exact(bytes_per_pixel)) {
        let value = stored
            .iter()
            .rev()
            .fold(0, |value, byte| (value << 8) | u32::from(*byte));
        *pixel = masks.colour(value);
    }
}

fn nibble(stretch: &[u8], step: usize) -> u8 {
    let byte = stretch.get(step / 2).copied().unwrap_or(0);
    if step.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 0x0f
    }
}

struct Masks {
    red: Channel,
    green: Channel,
    blue: Channel,
    alpha: Option<Channel>,
}

impl Masks {
    /// The channels of red, green, blue and alpha masks, for pixels of
    /// `depth` bits. Only alpha may be missing; the picture is then opaque.
    fn new([red, green, blue, alpha]: [u32; 4], depth: u16) -> Result<Self, Unreadable> {
        let missing = || Unreadable::Damaged("it leaves a colour without a mask".to_owned());
        Ok(Self {
            red: Channel::new(red, depth)?.ok_or_else(missing)?,
            green: Channel::new(green, depth)?.ok_or_else(missing)?,
            blue: Channel::new(blue, depth)?.ok_or_else(missing)?,
            alpha: Channel::new(alpha, depth)?,
        })
    }

    fn colour(&self, value: u32) -> u32 {
        let alpha = self.alpha.as_ref().map_or(255, |alpha| alpha.read(value));
        argb(
            self.red.read(value),
            self.green.read(value),
            self.blue.read(value),
            alpha,
        )
    }
}

struct Channel {
    shift: u32,
    mask: u32,
    scale: [u8; 256],
}

impl Channel {
    /// The channel a mask picks out, or nothing for an empty mask. A channel
    /// wider than eight bits is read from its top eight, which is all a
    /// picture here holds.
    fn new(mask: u32, depth: u16) -> Result<Option<Self>, Unreadable> {
        if mask == 0 {
            return Ok(None);
        }
        let mut shift = mask.trailing_zeros();
        let mut bits = (mask >> shift).trailing_ones();
        if bits != mask.count_ones() {
            return Err(Unreadable::Damaged(
                "its colour masks have gaps in them".to_owned(),
            ));
        }
        if shift + bits > u32::from(depth) {
            return Err(Unreadable::Damaged(
                "its colour masks reach past its pixels".to_owned(),
            ));
        }
        if bits > 8 {
            shift += bits - 8;
            bits = 8;
        }
        // Each value stands for the nearest of 256 levels, so that a
        // channel's highest value is full intensity at any width.
        let top = (1_u32 << bits) - 1;
        let mut scale = [0; 256];
        for (value, level) in (0..=top).zip(scale.iter_mut()) {
            *level = ((value * 255 + top / 2) / top) as u8;
        }
        Ok(Some(Self {
            shift,
            mask: top,
            scale,
        }))
    }

    fn read(&self, value: u32) -> u8 {
        self.scale[((value >> self.shift) & self.mask) as usize]
    }
}

/// A position or a count stored as a 32-bit field, as an index into the
/// bytes; one too large for this machine points past any file it holds.
fn widen(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

pub(super) fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let field = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(field.try_into().ok()?))
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let field = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(field.try_into().ok()?))
}

#[cfg(test)]
pub(super) mod tests {
    //! The drawings, builders and limits here are the icon reader's tests'
    //! too, since an icon keeps bitmaps.

    use super::{decode, decode_dib, dib_size, looks_like, size, Limits, Unreadable, BLACK};
    use crate::picture::{argb, Format};

    pub(in crate::picture) const ROOMY: Limits = Limits {
        max_edge: 4096,
        max_pixels: 4096 * 4096,
    };

    /// Small enough that a header a flipped byte enlarged cannot make a test
    /// allocate much.
    pub(in crate::picture) const SMALL: Limits = Limits {
        max_edge: 1024,
        max_pixels: 1 << 16,
    };

    // The drawings `fixtures/bmp_ico.py` wrote the fixtures from.

    pub(in crate::picture) fn colour(x: u32, y: u32, alpha: u8) -> u32 {
        argb(
            (x * 17 + y * 3) as u8,
            (y * 31 + x * 5) as u8,
            (x * y * 7 + 64) as u8,
            alpha,
        )
    }

    pub(in crate::picture) fn alpha(x: u32, y: u32) -> u8 {
        (x * 23 + y * 41) as u8
    }

    pub(in crate::picture) fn grey(x: u32, y: u32) -> u32 {
        let level = (x * 13 + y * 29) as u8;
        argb(level, level, level, 255)
    }

    pub(in crate::picture) fn lit(x: u32, y: u32) -> u32 {
        if (x + 2 * y).is_multiple_of(3) {
            WHITE
        } else {
            BLACK
        }
    }

    pub(in crate::picture) const PALETTE: [u32; 6] = [
        argb(255, 0, 0, 255),
        argb(0, 160, 0, 255),
        argb(0, 0, 255, 255),
        argb(255, 255, 0, 255),
        argb(0, 255, 255, 255),
        argb(40, 40, 40, 255),
    ];

    pub(in crate::picture) fn paletted(x: u32, y: u32) -> u32 {
        PALETTE[((x + 2 * y) % 6) as usize]
    }

    /// Where the masks the script wrote into its icons make them transparent.
    pub(in crate::picture) fn masked(x: u32, y: u32) -> bool {
        (x * 3 + y).is_multiple_of(5)
    }

    pub(in crate::picture) fn drawn(
        width: u32,
        height: u32,
        pixel: impl Fn(u32, u32) -> u32,
    ) -> Vec<u32> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| pixel(x, y))
            .collect()
    }

    /// FNV-1a over each pixel's four bytes, alpha first: the hash the script
    /// prints of what Pillow read.
    pub(in crate::picture) fn fnv(pixels: &[u32]) -> u64 {
        pixels
            .iter()
            .flat_map(|pixel| pixel.to_be_bytes())
            .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    /// `copies` copies of `bytes` with one to four bytes flipped in each, half
    /// of the flips among the first hundred bytes where the headers are. A
    /// seeded xorshift picks them, so every run flips the same ones.
    pub(in crate::picture) fn flipped(bytes: &[u8], seed: u64, copies: usize) -> Vec<Vec<u8>> {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        (0..copies)
            .map(|_| {
                let mut copy = bytes.to_vec();
                for _ in 0..=next() % 4 {
                    let random = next();
                    let reach = if random & 1 == 0 {
                        copy.len().min(100)
                    } else {
                        copy.len()
                    };
                    let at = (random >> 8) as usize % reach;
                    copy[at] ^= (random >> 32) as u8 | 1;
                }
                copy
            })
            .collect()
    }

    // Building bitmaps by hand, for what Pillow does not write.

    pub(in crate::picture) const RED: u32 = argb(255, 0, 0, 255);
    pub(in crate::picture) const GREEN: u32 = argb(0, 255, 0, 255);
    pub(in crate::picture) const BLUE: u32 = argb(0, 0, 255, 255);
    pub(in crate::picture) const WHITE: u32 = argb(255, 255, 255, 255);
    const FOUR: [u32; 4] = [RED, GREEN, BLUE, WHITE];

    fn file(header: &[u8], palette: &[u8], pixels: &[u8]) -> Vec<u8> {
        let offset = (14 + header.len() + palette.len()) as u32;
        let mut file = b"BM".to_vec();
        file.extend((offset + pixels.len() as u32).to_le_bytes());
        file.extend([0; 4]);
        file.extend(offset.to_le_bytes());
        file.extend(header);
        file.extend(palette);
        file.extend(pixels);
        file
    }

    pub(in crate::picture) fn info(
        width: i32,
        height: i32,
        depth: u16,
        compression: u32,
        colours: u32,
    ) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend(40_u32.to_le_bytes());
        header.extend(width.to_le_bytes());
        header.extend(height.to_le_bytes());
        header.extend(1_u16.to_le_bytes());
        header.extend(depth.to_le_bytes());
        for field in [compression, 0, 2835, 2835, colours, 0] {
            header.extend(field.to_le_bytes());
        }
        header
    }

    /// One of the longer versions of the header, `length` bytes long, with
    /// as many of the four `masks` as it has room for.
    fn version(
        length: usize,
        width: i32,
        depth: u16,
        compression: u32,
        masks: [u32; 4],
    ) -> Vec<u8> {
        let mut header = info(width, 1, depth, compression, 0);
        header[..4].copy_from_slice(&(length as u32).to_le_bytes());
        for mask in masks {
            header.extend(mask.to_le_bytes());
        }
        header.resize(length, 0);
        header
    }

    fn core(width: u16, height: u16, depth: u16) -> Vec<u8> {
        let mut header = 12_u32.to_le_bytes().to_vec();
        for field in [width, height, 1, depth] {
            header.extend(field.to_le_bytes());
        }
        header
    }

    /// Palette entries of four bytes: blue, green, red and a reserved one.
    pub(in crate::picture) fn palette(colours: &[u32]) -> Vec<u8> {
        colours
            .iter()
            .flat_map(|colour| {
                let [_, red, green, blue] = colour.to_be_bytes();
                [blue, green, red, 0]
            })
            .collect()
    }

    fn halves(values: &[u16]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn read(bytes: &[u8]) -> Vec<u32> {
        decode(bytes, ROOMY)
            .unwrap_or_else(|refusal| panic!("{refusal}"))
            .into_pixels()
    }

    fn damaged(bytes: &[u8]) -> bool {
        matches!(decode(bytes, ROOMY), Err(Unreadable::Damaged(_)))
    }

    /// Every fixture, the drawing in it, and the hash of the pixels Pillow
    /// read back from it.
    #[allow(clippy::type_complexity)]
    fn fixtures() -> [(&'static str, &'static [u8], fn(u32, u32) -> u32, u64); 5] {
        [
            (
                "bmp-1bit-13x7.bmp",
                include_bytes!("../../fixtures/bmp-1bit-13x7.bmp"),
                lit,
                0x86cd_b51b_b9c9_f8d9,
            ),
            (
                "bmp-8bit-grey-13x7.bmp",
                include_bytes!("../../fixtures/bmp-8bit-grey-13x7.bmp"),
                grey,
                0x957e_8d74_6667_ee75,
            ),
            (
                "bmp-8bit-palette-13x7.bmp",
                include_bytes!("../../fixtures/bmp-8bit-palette-13x7.bmp"),
                paletted,
                0x25b9_a7f1_74ae_7e73,
            ),
            (
                "bmp-24bit-13x7.bmp",
                include_bytes!("../../fixtures/bmp-24bit-13x7.bmp"),
                |x, y| colour(x, y, 255),
                0xc5fe_b5ca_9ec3_d710,
            ),
            // Pillow wrote the drawing's alpha into the fourth bytes, which a
            // bitmap file's reader leaves alone, and Pillow's did too.
            (
                "bmp-32bit-13x7.bmp",
                include_bytes!("../../fixtures/bmp-32bit-13x7.bmp"),
                |x, y| colour(x, y, 255),
                0xc5fe_b5ca_9ec3_d710,
            ),
        ]
    }

    /// 6x4 RLE8 fixture (bottom-up): 3 greens + 3-pixel literal stretch padded to even length; 2
    /// whites + jump (2 right, 1 up); 10-blue run clipped to row end (2); EOB leaving top row
    /// unwritten.
    fn runs_of_eight() -> Vec<u8> {
        let stream = [
            3, 1, 0, 3, 2, 3, 0, 0, 0, 0, 2, 3, 0, 2, 2, 1, 10, 2, 0, 0, 0, 1,
        ];
        file(&info(6, 4, 8, 1, 4), &palette(&FOUR), &stream)
    }

    /// 6x3 RLE4 fixture (bottom-up): 5-pixel alternating green/blue run + white; 5-pixel literal
    /// stretch + blue; jump 3 right + 3-pixel alternating white/green run; EOB.
    fn runs_of_four() -> Vec<u8> {
        let stream = [
            5, 0x12, 1, 0x30, 0, 0, 0, 5, 0x01, 0x23, 0x00, 0x00, 1, 0x20, 0, 0, 0, 2, 3, 0, 3,
            0x31, 0, 1,
        ];
        file(&info(6, 3, 4, 2, 4), &palette(&FOUR), &stream)
    }

    #[test]
    fn every_fixture_reads_as_the_picture_pillow_wrote_and_read_back() {
        for (name, bytes, pixel, hash) in fixtures() {
            assert!(looks_like(bytes), "{name}");
            assert!(looks_like(&bytes[..64]), "{name}: its first 64 bytes");
            assert_eq!(Format::of(bytes), Some(Format::Bmp), "{name}");
            let picture =
                decode(bytes, ROOMY).unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
            assert_eq!((picture.width(), picture.height()), (13, 7), "{name}");
            assert_eq!(picture.pixels(), drawn(13, 7, pixel), "{name}");
            assert_eq!(fnv(picture.pixels()), hash, "{name}");
            assert_eq!(crate::picture::decode(bytes, ROOMY), Ok(picture), "{name}");
        }
    }

    #[test]
    fn the_size_is_read_from_the_header_without_the_pixels() {
        for (name, bytes, ..) in fixtures() {
            assert_eq!(size(bytes), Ok((13, 7)), "{name}");
            assert_eq!(size(&bytes[..54]), Ok((13, 7)), "{name}: the headers alone");
            assert_eq!(size(&bytes[..40]), Err(Unreadable::Truncated), "{name}");
            assert_eq!(crate::picture::size(bytes), Ok((Format::Bmp, 13, 7)));
        }
        let top_down = file(&info(3, -5, 24, 0, 0), &[], &[]);
        assert_eq!(size(&top_down), Ok((3, 5)));
        assert_eq!(size(&file(&core(300, 2, 24), &[], &[])), Ok((300, 2)));
    }

    #[test]
    fn a_header_past_the_limits_is_refused_with_its_size_before_any_pixel_is_read() {
        let huge = file(&info(40_000, -40_000, 24, 0, 0), &[], &[]);
        assert_eq!(size(&huge), Ok((40_000, 40_000)));
        let too_large = Unreadable::TooLarge {
            width: 40_000,
            height: 40_000,
        };
        assert_eq!(decode(&huge, ROOMY), Err(too_large));
        let runs = file(&info(50_000, 3, 8, 1, 2), &[0; 8], &[]);
        assert_eq!(
            decode(&runs, ROOMY),
            Err(Unreadable::TooLarge {
                width: 50_000,
                height: 3
            })
        );
        let narrow = Limits {
            max_edge: 12,
            max_pixels: 1_000,
        };
        assert_eq!(
            decode(fixtures()[3].1, narrow),
            Err(Unreadable::TooLarge {
                width: 13,
                height: 7
            })
        );
    }

    #[test]
    fn a_lookalike_is_not_a_bitmap() {
        let text = b"BM, said the text file, and stopped.";
        assert!(!looks_like(text));
        assert_eq!(decode(text, ROOMY), Err(Unreadable::NotAPicture));
        assert_eq!(size(text), Err(Unreadable::NotAPicture));
        assert!(!looks_like(b"BM"));
        assert!(!looks_like(&[0; 64]));
        let real = fixtures()[3].1;
        let changed = |at: usize, value: u8| {
            let mut bytes = real.to_vec();
            bytes[at] = value;
            bytes
        };
        // A header length no version of the format has had.
        assert!(!looks_like(&changed(14, 41)));
        // Pixels said to start inside the header.
        assert!(!looks_like(&changed(10, 53)));
        assert!(
            looks_like(&changed(10, 55)),
            "but after it, a gap is allowed"
        );
        assert!(!looks_like(&changed(1, b'A')));
    }

    #[test]
    fn a_bitmap_cut_short_is_refused() {
        for (name, bytes, ..) in fixtures() {
            let length = bytes.len();
            for cut in [
                0,
                1,
                2,
                13,
                17,
                18,
                30,
                53,
                54,
                70,
                length / 2,
                length - 4,
                length - 1,
            ] {
                let refusal = decode(&bytes[..cut], ROOMY).expect_err(name);
                // Before the header's length there is nothing to call a
                // bitmap; after it, a bitmap that did not all arrive.
                let expected = if cut < 18 {
                    Unreadable::NotAPicture
                } else {
                    Unreadable::Truncated
                };
                assert_eq!(refusal, expected, "{name} cut at {cut}");
            }
        }
        assert_eq!(
            decode(&runs_of_eight()[..70], ROOMY),
            Err(Unreadable::Truncated)
        );
    }

    #[test]
    fn flipped_bytes_are_refused_or_read_but_never_panic() {
        let mut corpus: Vec<Vec<u8>> = fixtures()
            .iter()
            .map(|fixture| fixture.1.to_vec())
            .collect();
        corpus.push(runs_of_eight());
        corpus.push(runs_of_four());
        corpus.push(file(
            &version(124, 2, 32, 3, [0xff_0000, 0xff00, 0xff, 0xff00_0000]),
            &[],
            &[7; 8],
        ));
        corpus.push(file(
            &core(3, 2, 1),
            &[0, 0, 255, 255, 0, 0],
            &[0xa0, 0, 0, 0, 0x60, 0, 0, 0],
        ));
        corpus.push(file(
            &info(5, 1, 2, 0, 4),
            &palette(&FOUR),
            &[0xe4, 0xc0, 0, 0],
        ));
        corpus.push(file(
            &info(5, 1, 4, 0, 4),
            &palette(&FOUR),
            &[0x01, 0x23, 0x40, 0],
        ));
        corpus.push(file(
            &version(56, 2, 16, 3, [0x7c00, 0x03e0, 0x001f, 0x8000]),
            &[],
            &halves(&[0xfc00, 0x001f]),
        ));
        for (seed, original) in corpus.iter().enumerate() {
            for copy in flipped(original, seed as u64 + 1, 300) {
                let _ = looks_like(&copy);
                let _ = size(&copy);
                if let Ok(picture) = decode(&copy, SMALL) {
                    let count = picture.width() as usize * picture.height() as usize;
                    assert_eq!(picture.pixels().len(), count);
                }
                let dib = &copy[14..];
                let _ = dib_size(dib, true);
                if let Ok(read) = decode_dib(dib, true, SMALL) {
                    assert!(read.end <= dib.len());
                }
            }
        }
    }

    #[test]
    fn eight_bit_runs_follow_their_runs_stretches_jumps_and_ends() {
        let k = BLACK;
        #[rustfmt::skip]
        let expected = [
            k, k, k, k, k, k,
            k, k, k, k, BLUE, BLUE,
            WHITE, WHITE, k, k, k, k,
            GREEN, GREEN, GREEN, BLUE, WHITE, RED,
        ];
        assert_eq!(read(&runs_of_eight()), expected);
    }

    #[test]
    fn four_bit_runs_alternate_their_two_indices() {
        let k = BLACK;
        #[rustfmt::skip]
        let expected = [
            k, k, k, WHITE, GREEN, WHITE,
            RED, GREEN, BLUE, WHITE, RED, BLUE,
            GREEN, BLUE, GREEN, BLUE, GREEN, WHITE,
        ];
        assert_eq!(read(&runs_of_four()), expected);
    }

    #[test]
    fn runs_that_leave_their_row_or_the_picture_are_damage_except_long_eight_bit_runs() {
        let runs = |depth: u16, compression: u32, stream: &[u8]| {
            file(&info(4, 2, depth, compression, 4), &palette(&FOUR), stream)
        };
        assert!(damaged(&runs(4, 2, &[5, 0x11, 0, 1])), "a four-bit run");
        assert!(
            damaged(&runs(8, 1, &[0, 5, 1, 1, 1, 1, 1, 0, 0, 1])),
            "a stretch"
        );
        assert!(damaged(&runs(8, 1, &[0, 2, 0, 2])), "a jump past the top");
        assert!(damaged(&runs(8, 1, &[0, 2, 5, 0])), "a jump past the row");
        assert!(
            damaged(&runs(8, 1, &[9, 1, 0, 2, 0, 1])),
            "a jump from past the row"
        );
        // An eight-bit run longer than its row stops at the row's end.
        let k = BLACK;
        assert_eq!(
            read(&runs(8, 1, &[9, 1, 0, 1])),
            [k, k, k, k, GREEN, GREEN, GREEN, GREEN]
        );
        // Rows that all end need no end of the picture; a stream that stops
        // before either did not all arrive.
        assert_eq!(
            read(&runs(8, 1, &[4, 1, 0, 0, 4, 2, 0, 0])),
            [BLUE, BLUE, BLUE, BLUE, GREEN, GREEN, GREEN, GREEN]
        );
        assert_eq!(
            decode(&runs(8, 1, &[4, 1]), ROOMY),
            Err(Unreadable::Truncated)
        );
        assert_eq!(
            decode(&runs(8, 1, &[0, 3, 1]), ROOMY),
            Err(Unreadable::Truncated)
        );
        // Run-length coding cannot be stored top down.
        let upside = file(&info(4, -2, 8, 1, 4), &palette(&FOUR), &[0, 1]);
        assert!(damaged(&upside));
    }

    #[test]
    fn four_and_two_bit_indices_are_read_high_bits_first() {
        // A header naming no count of colours has as many as its indices
        // can name: sixteen.
        let sixteen: Vec<u32> = (0..16_u8)
            .map(|index| argb(index * 16, 255 - index * 16, index * 8, 255))
            .collect();
        let rows = [0x01, 0x23, 0x40, 0, 0xfe, 0xdc, 0xb0, 0];
        let four = file(&info(5, 2, 4, 0, 0), &palette(&sixteen), &rows);
        let wanted: Vec<u32> = [15, 14, 13, 12, 11, 0, 1, 2, 3, 4]
            .iter()
            .map(|index| sixteen[*index])
            .collect();
        assert_eq!(read(&four), wanted);
        let two = file(
            &info(5, 1, 2, 0, 4),
            &palette(&FOUR),
            &[0b1110_0100, 0b1100_0000, 0, 0],
        );
        assert_eq!(read(&two), [WHITE, BLUE, GREEN, RED, WHITE]);
    }

    #[test]
    fn sixteen_bit_colours_are_five_five_five_unless_masks_say_otherwise() {
        // Three pixels make six bytes, padded to eight.
        let plain = halves(&[0x7c00, 0x03e0, 0x001f, 0, 0x7fff, 0x0000, 0x4210, 0]);
        let grey = argb(132, 132, 132, 255);
        assert_eq!(
            read(&file(&info(3, 2, 16, 0, 0), &[], &plain)),
            [WHITE, BLACK, grey, RED, GREEN, BLUE]
        );
        // Five-six-five, with the masks right behind a forty-byte header.
        let mut header = info(3, 1, 16, 3, 0);
        for mask in [0xf800_u32, 0x07e0, 0x001f] {
            header.extend(mask.to_le_bytes());
        }
        let pixels = halves(&[0xf800, 0x07e0, 0x8410, 0]);
        assert_eq!(
            read(&file(&header, &[], &pixels)),
            [RED, GREEN, argb(132, 130, 132, 255)]
        );
    }

    #[test]
    fn a_core_header_has_three_byte_palette_entries_and_no_count_of_them() {
        let one = file(
            &core(3, 2, 1),
            &[0, 0, 255, 255, 0, 0],
            &[0b1010_0000, 0, 0, 0, 0b0110_0000, 0, 0, 0],
        );
        assert_eq!(read(&one), [RED, BLUE, BLUE, BLUE, RED, BLUE]);
        // A core header's eight-bit palette always has all 256 colours.
        let colours: Vec<u8> = (0..=255_u8)
            .flat_map(|index| [index, 255 - index, index / 2])
            .collect();
        let eight = file(&core(2, 1, 8), &colours, &[7, 200, 0, 0]);
        assert_eq!(
            read(&eight),
            [argb(3, 248, 7, 255), argb(100, 55, 200, 255)]
        );
        let deep = file(&core(2, 1, 24), &[], &[1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(read(&deep), [argb(3, 2, 1, 255), argb(6, 5, 4, 255)]);
    }

    #[test]
    fn a_negative_height_stores_the_rows_top_down() {
        let rows = [1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
        let (first, second) = (
            [argb(3, 2, 1, 255), argb(6, 5, 4, 255)],
            [argb(9, 8, 7, 255), argb(12, 11, 10, 255)],
        );
        let down = read(&file(&info(2, -2, 24, 0, 0), &[], &rows));
        assert_eq!(down, [first, second].concat());
        let up = read(&file(&info(2, 2, 24, 0, 0), &[], &rows));
        assert_eq!(up, [second, first].concat());
    }

    #[test]
    fn thirty_two_bits_carry_alpha_only_where_a_mask_names_it() {
        let stored = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80];
        let with_alpha = [argb(0x30, 0x20, 0x10, 0x40), argb(0x70, 0x60, 0x50, 0x80)];
        let opaque = with_alpha.map(|pixel| pixel | 0xff00_0000);
        let bgra = [0xff_0000, 0xff00, 0xff, 0xff00_0000];
        // The fifth version of the header, with an alpha mask in it.
        let v5 = file(&version(124, 2, 32, 3, bgra), &[], &stored);
        assert_eq!(read(&v5), with_alpha);
        let rgba = [0xff00_0000, 0xff_0000, 0xff00, 0xff];
        let reversed = file(&version(124, 2, 32, 3, rgba), &[], &stored);
        assert_eq!(
            read(&reversed),
            [argb(0x40, 0x30, 0x20, 0x10), argb(0x80, 0x70, 0x60, 0x50)]
        );
        // Four masks behind a forty-byte header, which BI_ALPHABITFIELDS says.
        let mut header = info(2, 1, 32, 6, 0);
        for mask in bgra {
            header.extend(mask.to_le_bytes());
        }
        assert_eq!(read(&file(&header, &[], &stored)), with_alpha);
        // The second version has room for three masks only.
        assert_eq!(
            read(&file(&version(52, 2, 32, 3, bgra), &[], &stored)),
            opaque
        );
        // Uncompressed thirty-two bits are opaque, whatever the fourth byte
        // and whatever the header.
        assert_eq!(read(&file(&info(2, 1, 32, 0, 0), &[], &stored)), opaque);
        assert_eq!(
            read(&file(&version(108, 2, 32, 0, bgra), &[], &stored)),
            opaque
        );
        // Sixteen bits can carry alpha too: one bit of it, in the third
        // version.
        let v3 = version(56, 2, 16, 3, [0x7c00, 0x03e0, 0x001f, 0x8000]);
        let pixels = halves(&[0xfc00, 0x001f]);
        assert_eq!(read(&file(&v3, &[], &pixels)), [RED, BLUE & 0x00ff_ffff]);
    }

    #[test]
    fn masks_that_cannot_describe_a_pixel_are_damage() {
        let with =
            |depth: u16, masks: [u32; 4]| file(&version(56, 1, depth, 3, masks), &[], &[0; 4]);
        assert!(
            damaged(&with(32, [0x00ff_00ff, 0xff00, 0xff, 0])),
            "a mask with a gap"
        );
        assert!(
            damaged(&with(32, [0, 0xff00, 0xff, 0])),
            "a colour with no mask"
        );
        assert!(
            damaged(&with(16, [0x1f_0000, 0x07e0, 0x001f, 0])),
            "a mask past the pixel"
        );
        assert!(
            damaged(&with(24, [0xff_0000, 0xff00, 0xff, 0])),
            "masks on twenty-four bits"
        );
    }

    #[test]
    fn a_header_that_contradicts_itself_is_damage() {
        let mut planes = info(1, 1, 24, 0, 0);
        planes[12] = 2;
        assert!(damaged(&file(&planes, &[], &[0; 4])));
        assert!(damaged(&file(&info(-1, 1, 24, 0, 0), &[], &[0; 4])));
        assert!(
            damaged(&file(&info(1, 1, 3, 0, 0), &[], &[0; 4])),
            "three bits a pixel"
        );
        assert!(
            damaged(&file(&info(1, 1, 8, 9, 0), &[], &[0; 4])),
            "an unknown coding"
        );
        let too_many = file(&info(1, 1, 8, 0, 300), &[0; 1200], &[0; 4]);
        assert!(damaged(&too_many), "more colours than eight bits can name");
        assert!(matches!(
            dib_size(&[41, 0, 0, 0], false),
            Err(Unreadable::Damaged(_))
        ));
        assert!(
            damaged(&file(&info(0, 1, 24, 0, 0), &[], &[])),
            "no pixels at all"
        );
    }

    #[test]
    fn what_is_not_read_here_is_named() {
        let unsupported = |bytes: &[u8], what: &str| {
            assert_eq!(
                decode(bytes, ROOMY),
                Err(Unreadable::Unsupported(what.to_owned()))
            );
        };
        unsupported(
            &file(&info(1, 1, 0, 4, 0), &[], &[0xff, 0xd8]),
            "JPEG compression",
        );
        unsupported(
            &file(&info(1, 1, 0, 5, 0), &[], &[0x89, b'P']),
            "PNG compression",
        );
        unsupported(&file(&info(1, 1, 32, 11, 0), &[], &[0; 4]), "CMYK colour");
        unsupported(
            &file(&info(1, 1, 64, 0, 0), &[], &[0; 8]),
            "sixty-four bits a pixel",
        );
        for length in [16, 64] {
            let mut os2 = info(1, 1, 24, 0, 0);
            os2[..4].copy_from_slice(&(length as u32).to_le_bytes());
            os2.resize(length, 0);
            let os2 = file(&os2, &[], &[0; 4]);
            assert!(looks_like(&os2), "it is a bitmap");
            unsupported(&os2, "an OS/2 2.x bitmap header");
        }
    }

    #[test]
    fn an_index_past_the_palette_is_black() {
        // The paletted fixture has six colours, and its pixels start at 78,
        // bottom row first.
        let mut bytes = fixtures()[2].1.to_vec();
        assert_eq!(&bytes[10..14], &78_u32.to_le_bytes());
        bytes[78] = 6;
        bytes[79] = 200;
        let mut expected = drawn(13, 7, paletted);
        expected[6 * 13] = BLACK;
        expected[6 * 13 + 1] = BLACK;
        assert_eq!(read(&bytes), expected);
        // One colour named, and the other index of a one-bit picture.
        let one = file(
            &info(2, 1, 1, 0, 1),
            &palette(&[WHITE]),
            &[0b0100_0000, 0, 0, 0],
        );
        assert_eq!(read(&one), [WHITE, BLACK]);
    }

    #[test]
    fn the_icon_form_halves_its_height_and_reads_alpha_from_thirty_two_bits() {
        // Two rows stated, of which the first holds the colours and the
        // second is the space an icon's mask takes.
        let mut dib = info(2, 2, 32, 0, 0);
        dib.extend([0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80]);
        dib.extend([0x40, 0, 0, 0]);
        assert_eq!(dib_size(&dib, true), Ok((2, 1)));
        assert_eq!(dib_size(&dib, false), Ok((2, 2)));
        let icon = decode_dib(&dib, true, ROOMY).expect("an icon's bitmap");
        assert_eq!((icon.width, icon.height, icon.end), (2, 1, 48));
        assert_eq!(
            icon.pixels,
            [argb(0x30, 0x20, 0x10, 0x40), argb(0x70, 0x60, 0x50, 0x80)]
        );
        // A pixel a run-length stream leaves alone is clear in an icon.
        let mut runs = info(3, 2, 8, 1, 2);
        runs.extend(palette(&[RED, GREEN]));
        runs.extend([1, 1, 0, 1]);
        let icon = decode_dib(&runs, true, ROOMY).expect("an icon's runs");
        assert_eq!((icon.pixels, icon.end), (vec![GREEN, 0, 0], 52));
    }

    #[test]
    fn indexed_decoding_preserves_rows_palettes_masks_and_runs() {
        let mut corpus: Vec<Vec<u8>> = fixtures()
            .iter()
            .map(|fixture| fixture.1.to_vec())
            .collect();
        corpus.extend([runs_of_eight(), runs_of_four()]);
        let rows: Vec<u8> = (0..2 * 1_032)
            .map(|index| ((index / 1_032 + index % 1_032) % FOUR.len()) as u8)
            .collect();
        for height in [2, -2] {
            corpus.push(file(&info(1_031, height, 8, 0, 4), &palette(&FOUR), &rows));
        }
        corpus.push(file(
            &version(56, 2, 32, 3, [0xff00_0000, 0xff_0000, 0xff00, 0xff]),
            &[],
            &[0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80],
        ));
        corpus.push(file(
            &core(3, 2, 1),
            &[0, 0, 255, 255, 0, 0],
            &[0xa0, 0, 0, 0, 0x60, 0, 0, 0],
        ));
        for bytes in corpus {
            let scratch = super::Scratch::for_test();
            let memory = decode(&bytes, ROOMY).unwrap();
            let stored = super::decode_indexed(&bytes, ROOMY, &scratch).unwrap();
            assert_eq!(
                (stored.width(), stored.height()),
                (memory.width() as u32, memory.height() as u32)
            );
            for y in 0..stored.height() {
                for x in 0..stored.width() {
                    assert_eq!(
                        stored.pixel(x, y).unwrap(),
                        memory.pixel(x as i32, y as i32)
                    );
                }
            }
            for cut in [0, 17, 30, bytes.len() - 1] {
                assert_eq!(
                    super::decode_indexed(&bytes[..cut], ROOMY, &scratch).err(),
                    decode(&bytes[..cut], ROOMY).err()
                );
            }
        }
        let scratch = super::Scratch::for_test();
        for (depth, coding, stream) in [
            (4, 2, &[5, 0x11, 0, 1][..]),
            (8, 1, &[0, 2, 0, 2][..]),
            (8, 1, &[0, 5, 1, 1, 1, 1, 1, 0, 0, 1][..]),
        ] {
            let bytes = file(&info(4, 2, depth, coding, 4), &palette(&FOUR), stream);
            assert_eq!(
                super::decode_indexed(&bytes, ROOMY, &scratch).err(),
                decode(&bytes, ROOMY).err()
            );
        }
        let mut dib = info(3, 2, 8, 1, 2);
        dib.extend(palette(&[RED, GREEN]));
        dib.extend([1, 1, 0, 1]);
        let memory = decode_dib(&dib, true, ROOMY).unwrap();
        let (stored, end) = super::decode_dib_indexed(&dib, true, ROOMY, &scratch).unwrap();
        assert_eq!(end, memory.end);
        for (x, colour) in memory.pixels.iter().enumerate() {
            assert_eq!(stored.pixel(x as u32, 0).unwrap(), *colour);
        }
    }
}
