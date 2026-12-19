//! ICO/CUR decoder matching image 0.25 entry selection (deepest, then largest) and mask rules
//! (bitmap height is 2x rows with trailing 1-bit mask applied if entry length allows; all-zero
//! 32-bit alpha stays transparent), while accepting PNG entries of any color type and refusing bare
//! PNG/BMP.

use super::bmp::{self, u16_at, u32_at, Dib};
use super::scratch::{Raster, Scratch};
use super::{check, finished, png_size, Limits, Picture, Unreadable, PNG_SIGNATURE};

/// The directory's own header: a reserved word, the kind of file, and how
/// many entries follow.
const DIRECTORY: usize = 6;

const ENTRY: usize = 16;

pub(super) const LOOKS_LIKE_BYTES: usize = DIRECTORY + ENTRY;

const ICON: u16 = 1;
const CURSOR: u16 = 2;

/// More entries than any icon has. A count past it is more likely the start
/// of some other file than an icon.
const MOST_ENTRIES: usize = 512;

/// Identify ICO/CUR from header plus first entry (64 bytes max needed): header starts mostly zero
/// like other formats, so also validate planes/bpp (or cursor hotspot inside image) and data offset
/// past directory.
pub fn looks_like(bytes: &[u8]) -> bool {
    let (Some((kind, count)), Some(line)) =
        (counted(bytes), bytes.get(DIRECTORY..DIRECTORY + ENTRY))
    else {
        return false;
    };
    let first = Entry::read(line);
    let plausible = match kind {
        ICON => first.planes <= 1 && matches!(first.depth, 0 | 1 | 2 | 4 | 8 | 16 | 24 | 32),
        _ => u32::from(first.planes) < first.width && u32::from(first.depth) < first.height,
    };
    plausible
        && first.length > 0
        && u64::from(first.offset) >= u64::try_from(DIRECTORY + ENTRY * count).unwrap_or(u64::MAX)
}

/// Read selected entry's size from its own header rather than the directory (which stores 1 byte
/// per axis and calls >=256 256); errors if not ICO, truncated, or header sizes disagree.
pub fn size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    let (entry, directory_end) = chosen(bytes)?;
    let (data, whole) = entry.data(bytes, directory_end)?;
    let (_, width, height) =
        header(data).map_err(|refusal| if whole { overlong(refusal) } else { refusal })?;
    entry.agrees(width, height)?;
    Ok((width, height))
}

/// Decode the deepest (then largest) entry; refuses bare PNG/BMP, sizes past limits, truncation, or
/// contradicting headers.
pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    let (entry, directory_end) = chosen(bytes)?;
    let (data, whole) = entry.data(bytes, directory_end)?;
    if !whole {
        return Err(Unreadable::Truncated);
    }
    let (kind, width, height) = header(data).map_err(overlong)?;
    entry.agrees(width, height)?;
    match kind {
        Kind::Png => {
            check(width, height, limits)?;
            let (width, height, pixels) = super::png_shown(data, width, height, limits)?;
            finished(width, height, pixels)
        }
        Kind::Bitmap => {
            let dib = bmp::decode_dib(data, true, limits).map_err(overlong)?;
            let (width, height) = (dib.width, dib.height);
            finished(width, height, masked(dib, data)?)
        }
    }
}

/// Reads the same selected entry as [`decode`] into private temporary
/// storage, applying a bitmap's transparency mask there in bounded spans.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &Scratch,
) -> Result<Raster, Unreadable> {
    let (entry, directory_end) = chosen(bytes)?;
    let (data, whole) = entry.data(bytes, directory_end)?;
    if !whole {
        return Err(Unreadable::Truncated);
    }
    let (kind, width, height) = header(data).map_err(overlong)?;
    entry.agrees(width, height)?;
    match kind {
        Kind::Png => {
            check(width, height, limits)?;
            crate::png::decode_indexed(data, limits, scratch).map_err(overlong)
        }
        Kind::Bitmap => {
            let (pixels, end) =
                bmp::decode_dib_indexed(data, true, limits, scratch).map_err(overlong)?;
            masked_indexed(pixels, end, data)
        }
    }
}

enum Kind {
    Png,
    Bitmap,
}

#[derive(Clone, Copy)]
struct Entry {
    /// The size the directory gives, where a zero byte stands for 256.
    width: u32,
    height: u32,
    /// The colour planes the directory gives, zero or one. A cursor keeps
    /// its hotspot's column here instead.
    planes: u16,
    /// The bits a pixel the directory gives. A cursor keeps its hotspot's
    /// row here instead, which `image` compared all the same.
    depth: u16,
    length: u32,
    offset: u32,
}

impl Entry {
    fn read(line: &[u8]) -> Self {
        let edge = |at: usize| match line.get(at).copied().unwrap_or(0) {
            0 => 256,
            edge => u32::from(edge),
        };
        Self {
            width: edge(0),
            height: edge(1),
            planes: u16_at(line, 4).unwrap_or(0),
            depth: u16_at(line, 6).unwrap_or(0),
            length: u32_at(line, 8).unwrap_or(0),
            offset: u32_at(line, 12).unwrap_or(0),
        }
    }

    fn rank(&self) -> (u16, u32) {
        (self.depth, self.width * self.height)
    }

    /// The entry's bytes as far as the file holds them, and whether it holds
    /// all of them.
    fn data<'a>(
        &self,
        file: &'a [u8],
        directory_end: usize,
    ) -> Result<(&'a [u8], bool), Unreadable> {
        let start = usize::try_from(self.offset).unwrap_or(usize::MAX);
        if start < directory_end {
            return Err(Unreadable::Damaged(
                "one of its pictures overlaps its directory".to_owned(),
            ));
        }
        let end = start.saturating_add(usize::try_from(self.length).unwrap_or(usize::MAX));
        let data = file
            .get(start..end.min(file.len()))
            .ok_or(Unreadable::Truncated)?;
        Ok((data, end <= file.len()))
    }

    /// Refuses a picture whose own size is not the one the directory gives,
    /// as `image` did; a picture past 255 pixels a side is 256 to the
    /// directory.
    fn agrees(&self, width: u32, height: u32) -> Result<(), Unreadable> {
        if self.width == width.min(256) && self.height == height.min(256) {
            return Ok(());
        }
        Err(Unreadable::Damaged(format!(
            "its directory calls a picture {} by {} pixels that is {width} by {height}",
            self.width, self.height
        )))
    }
}

fn counted(bytes: &[u8]) -> Option<(u16, usize)> {
    let (reserved, kind, count) = (u16_at(bytes, 0)?, u16_at(bytes, 2)?, u16_at(bytes, 4)?);
    let count = usize::from(count);
    (reserved == 0 && matches!(kind, ICON | CURSOR) && (1..=MOST_ENTRIES).contains(&count))
        .then_some((kind, count))
}

fn directory(bytes: &[u8]) -> Result<&[u8], Unreadable> {
    let (_, count) = counted(bytes).ok_or(Unreadable::NotAPicture)?;
    bytes
        .get(DIRECTORY..DIRECTORY + ENTRY * count)
        .ok_or(Unreadable::Truncated)
}

/// Select deepest then largest entry using image 0.25's tie-breaker: if the last directory entry
/// ties for best it wins, otherwise the first tied entry wins.
fn chosen(bytes: &[u8]) -> Result<(Entry, usize), Unreadable> {
    let entries = directory(bytes)?;
    let mut all = entries
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .map(|line| Entry::read(line));
    let last = all.next_back().ok_or(Unreadable::NotAPicture)?;
    let best = all.fold(last, |best, entry| {
        if entry.rank() > best.rank() {
            entry
        } else {
            best
        }
    });
    Ok((best, DIRECTORY + entries.len()))
}

fn header(data: &[u8]) -> Result<(Kind, u32, u32), Unreadable> {
    if data.starts_with(&PNG_SIGNATURE) {
        let (width, height) = png_size(data)?;
        Ok((Kind::Png, width, height))
    } else if data.len() < PNG_SIGNATURE.len() {
        Err(Unreadable::Truncated)
    } else {
        let (width, height) = bmp::dib_size(data, true)?;
        Ok((Kind::Bitmap, width, height))
    }
}

/// A reading that ran out of an entry the file holds whole: the entry is
/// longer than the directory says, which is a contradiction rather than a
/// download cut short.
fn overlong(refusal: Unreadable) -> Unreadable {
    match refusal {
        Unreadable::Truncated => {
            Unreadable::Damaged("one of its pictures is longer than its directory says".to_owned())
        }
        refusal => refusal,
    }
}

/// Apply trailing 1-bpp bottom-up AND mask (rows 4-byte padded, set bit = transparent); ending
/// right after color data (no mask) is accepted like image 0.25, while a partial mask is damaged.
fn masked(dib: Dib, data: &[u8]) -> Result<Vec<u32>, Unreadable> {
    let Dib {
        width,
        height,
        mut pixels,
        end,
    } = dib;
    let width = usize::try_from(width).map_err(|_| Unreadable::OutOfMemory)?;
    let height = usize::try_from(height).map_err(|_| Unreadable::OutOfMemory)?;
    let row = width.div_ceil(32) * 4;
    let after = data.get(end..).unwrap_or(&[]);
    if after.is_empty() {
        return Ok(pixels);
    }
    let mask = row
        .checked_mul(height)
        .and_then(|length| after.get(..length))
        .ok_or_else(|| Unreadable::Damaged("its transparency mask is cut short".to_owned()))?;
    for (bits, line) in mask
        .chunks_exact(row)
        .zip(pixels.chunks_exact_mut(width).rev())
    {
        for (x, pixel) in line.iter_mut().enumerate() {
            if bits
                .get(x / 8)
                .is_some_and(|byte| (byte & (0x80 >> (x % 8))) != 0)
            {
                *pixel &= 0x00ff_ffff;
            }
        }
    }
    Ok(pixels)
}

fn masked_indexed(pixels: Raster, end: usize, data: &[u8]) -> Result<Raster, Unreadable> {
    let width = usize::try_from(pixels.width()).map_err(|_| Unreadable::OutOfMemory)?;
    let height = usize::try_from(pixels.height()).map_err(|_| Unreadable::OutOfMemory)?;
    let row = width.div_ceil(32) * 4;
    let after = data.get(end..).unwrap_or(&[]);
    if after.is_empty() {
        return Ok(pixels);
    }
    let mask = row
        .checked_mul(height)
        .and_then(|length| after.get(..length))
        .ok_or_else(|| Unreadable::Damaged("its transparency mask is cut short".to_owned()))?;
    let mut line = [0; 1_024];
    for (stored_y, bits) in mask.chunks_exact(row).enumerate() {
        let y = (height - 1 - stored_y) as u32;
        for x in (0..width).step_by(line.len()) {
            let count = (width - x).min(line.len());
            let line = &mut line[..count];
            pixels.read_span(y, x as u32, line)?;
            for (step, pixel) in line.iter_mut().enumerate() {
                let column = x + step;
                if bits[column / 8] & (0x80 >> (column % 8)) != 0 {
                    *pixel &= 0x00ff_ffff;
                }
            }
            pixels.write_span(y, x as u32, line)?;
        }
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::{decode, looks_like, size, Limits, Unreadable};
    use crate::picture::bmp::tests::{
        alpha, colour, drawn, flipped, fnv, info, lit, masked, palette, paletted, BLUE, GREEN, RED,
        ROOMY, SMALL,
    };
    use crate::picture::{argb, Format};

    /// Every fixture, the side of the entry a reader chooses in it, the
    /// drawing in that entry, and the hash of the pixels Pillow read from it.
    #[allow(clippy::type_complexity)]
    fn fixtures() -> [(&'static str, &'static [u8], u32, fn(u32, u32) -> u32, u64); 5] {
        [
            (
                "ico-png-16-32-48.ico",
                include_bytes!("../../fixtures/ico-png-16-32-48.ico"),
                48,
                |x, y| colour(x, y, alpha(x, y)),
                0x5694_634b_b05f_9a45,
            ),
            (
                "ico-bmp-24bit-masked.ico",
                include_bytes!("../../fixtures/ico-bmp-24bit-masked.ico"),
                32,
                |x, y| clear_where_masked(colour(x, y, 255), x, y),
                0x2d97_8606_39d9_11de,
            ),
            // The thirty-two-bit entry, chosen over the twenty-four-bit one
            // of the same size: its own alpha, and no mask behind it.
            (
                "ico-bmp-24-and-32bit.ico",
                include_bytes!("../../fixtures/ico-bmp-24-and-32bit.ico"),
                32,
                |x, y| colour(x, y, alpha(x, y)),
                0xbe67_157b_8f0b_3ca5,
            ),
            (
                "ico-bmp-8bit-palette.ico",
                include_bytes!("../../fixtures/ico-bmp-8bit-palette.ico"),
                32,
                |x, y| clear_where_masked(paletted(x, y), x, y),
                0x9602_bafa_7976_aac4,
            ),
            // Pillow writes a mask that clears nothing.
            (
                "ico-bmp-1bit.ico",
                include_bytes!("../../fixtures/ico-bmp-1bit.ico"),
                32,
                lit,
                0x9cd5_2c40_c804_4c9d,
            ),
        ]
    }

    fn clear_where_masked(pixel: u32, x: u32, y: u32) -> u32 {
        if masked(x, y) {
            pixel & 0x00ff_ffff
        } else {
            pixel
        }
    }

    /// An icon file, or a cursor by `kind`, of entries given as their
    /// directory's width and height bytes, its depth word and their data,
    /// laid out one after another behind the directory.
    fn icon(kind: u16, entries: &[(u8, u8, u16, Vec<u8>)]) -> Vec<u8> {
        let mut file = Vec::new();
        for field in [0, kind, entries.len() as u16] {
            file.extend(field.to_le_bytes());
        }
        let mut offset = 6 + 16 * entries.len();
        for (width, height, depth, data) in entries {
            file.extend([*width, *height, 0, 0]);
            file.extend(1_u16.to_le_bytes());
            file.extend(depth.to_le_bytes());
            file.extend((data.len() as u32).to_le_bytes());
            file.extend((offset as u32).to_le_bytes());
            offset += data.len();
        }
        for (.., data) in entries {
            file.extend(data);
        }
        file
    }

    /// A bitmap entry: a forty-byte header stating twice the height, then
    /// the palette, the colour rows and the mask as given.
    fn bitmap(
        width: i32,
        height: i32,
        depth: u16,
        colours: &[u32],
        rows: &[u8],
        mask: &[u8],
    ) -> Vec<u8> {
        let mut data = info(width, height * 2, depth, 0, colours.len() as u32);
        data.extend(palette(colours));
        data.extend(rows);
        data.extend(mask);
        data
    }

    /// The drawing's colours as twenty-four-bit rows, bottom row first and
    /// each padded to four bytes.
    fn colour_rows(width: u32, height: u32) -> Vec<u8> {
        let mut rows = Vec::new();
        for y in (0..height).rev() {
            let start = rows.len();
            for x in 0..width {
                let [_, red, green, blue] = colour(x, y, 255).to_be_bytes();
                rows.extend([blue, green, red]);
            }
            rows.resize(start + (width as usize * 3).div_ceil(4) * 4, 0);
        }
        rows
    }

    fn mask_rows(width: u32, height: u32, clear: impl Fn(u32, u32) -> bool) -> Vec<u8> {
        let row = (width as usize).div_ceil(32) * 4;
        let mut mask = vec![0; row * height as usize];
        for (stored, y) in (0..height).rev().enumerate() {
            for x in 0..width {
                if clear(x, y) {
                    mask[stored * row + x as usize / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        mask
    }

    fn png(width: u32, height: u32, pixel: u32) -> Vec<u8> {
        let [alpha, red, green, blue] = pixel.to_be_bytes();
        let rgba = [red, green, blue, alpha].repeat((width * height) as usize);
        crate::png::encode(width, height, &rgba).expect("a PNG")
    }

    fn damaged(refusal: Result<impl std::fmt::Debug, Unreadable>) -> bool {
        matches!(refusal, Err(Unreadable::Damaged(_)))
    }

    #[test]
    fn every_fixture_reads_as_the_entry_image_chose_and_pillow_read() {
        for (name, bytes, side, pixel, hash) in fixtures() {
            assert!(looks_like(bytes), "{name}");
            assert!(looks_like(&bytes[..64]), "{name}: its first 64 bytes");
            assert_eq!(Format::of(bytes), Some(Format::Ico), "{name}");
            let picture =
                decode(bytes, ROOMY).unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
            assert_eq!(
                (picture.width(), picture.height()),
                (side as i32, side as i32),
                "{name}"
            );
            assert_eq!(picture.pixels(), drawn(side, side, pixel), "{name}");
            assert_eq!(fnv(picture.pixels()), hash, "{name}");
            assert_eq!(size(bytes), Ok((side, side)), "{name}");
            assert_eq!(crate::picture::size(bytes), Ok((Format::Ico, side, side)));
            assert_eq!(crate::picture::decode(bytes, ROOMY), Ok(picture), "{name}");
        }
    }

    #[test]
    fn the_largest_of_the_deepest_entries_is_chosen() {
        // The fixture's three sizes are all thirty-two bits.
        assert_eq!(size(fixtures()[0].1), Ok((48, 48)));
        // A deeper entry wins over a larger one, in either order.
        let shallow = bitmap(32, 32, 8, &[RED, GREEN], &[1; 32 * 32], &[0; 4 * 32]);
        let deep = png(16, 16, BLUE);
        for entries in [
            [(32, 32, 8, shallow.clone()), (16, 16, 32, deep.clone())],
            [(16, 16, 32, deep), (32, 32, 8, shallow.clone())],
        ] {
            let file = icon(1, &entries);
            assert_eq!(size(&file), Ok((16, 16)));
            assert_eq!(
                decode(&file, ROOMY).expect("the deep entry").pixel(5, 5),
                BLUE
            );
        }
        let alone = icon(1, &[(32, 32, 8, shallow)]);
        assert_eq!(
            decode(&alone, ROOMY)
                .expect("the shallow entry")
                .pixel(5, 5),
            GREEN
        );
        // Of entries that tie, the last is read when it is among them, and
        // the first of them otherwise.
        let tied = icon(
            1,
            &[(2, 2, 32, png(2, 2, RED)), (2, 2, 32, png(2, 2, BLUE))],
        );
        assert_eq!(decode(&tied, ROOMY).expect("a tie").pixel(0, 0), BLUE);
        let tied = icon(
            1,
            &[
                (2, 2, 32, png(2, 2, RED)),
                (2, 2, 32, png(2, 2, GREEN)),
                (1, 1, 32, png(1, 1, BLUE)),
            ],
        );
        assert_eq!(decode(&tied, ROOMY).expect("a tie").pixel(0, 0), RED);
    }

    #[test]
    fn the_and_mask_makes_pixels_transparent_at_any_width() {
        // Five pixels take fifteen bytes of colour, padded to sixteen, and
        // five bits of mask, padded to four bytes.
        let entry = bitmap(5, 3, 24, &[], &colour_rows(5, 3), &mask_rows(5, 3, masked));
        let file = icon(1, &[(5, 3, 24, entry)]);
        let expected = drawn(5, 3, |x, y| clear_where_masked(colour(x, y, 255), x, y));
        assert_eq!(
            decode(&file, ROOMY).expect("a masked icon").into_pixels(),
            expected
        );
        let sixteen: Vec<u32> = (0..16_u8)
            .map(|index| argb(index * 15, 255 - index * 15, index, 255))
            .collect();
        let mut indices = Vec::new();
        for y in (0..3_u32).rev() {
            let mut row = [0_u8; 4];
            for x in 0..5_u32 {
                row[x as usize / 2] |= (((x + y) % 16) as u8) << (4 * (1 - x % 2));
            }
            indices.extend(row);
        }
        let entry = bitmap(5, 3, 4, &sixteen, &indices, &mask_rows(5, 3, masked));
        let file = icon(1, &[(5, 3, 4, entry)]);
        let expected = drawn(5, 3, |x, y| {
            clear_where_masked(sixteen[((x + y) % 16) as usize], x, y)
        });
        assert_eq!(
            decode(&file, ROOMY).expect("a four-bit icon").into_pixels(),
            expected
        );
    }

    #[test]
    fn a_thirty_two_bit_entry_keeps_its_alpha_under_its_mask() {
        // Two by two, bottom row first, in blue, green, red and alpha.
        let rows = [
            10, 20, 30, 0x80, 40, 50, 60, 0x00, 70, 80, 90, 0x40, 100, 110, 120, 0xff,
        ];
        // The mask clears the top row's second pixel, whose alpha is opaque.
        let mask = mask_rows(2, 2, |x, y| (x, y) == (1, 0));
        let file = icon(1, &[(2, 2, 32, bitmap(2, 2, 32, &[], &rows, &mask))]);
        assert_eq!(
            decode(&file, ROOMY)
                .expect("an icon with alpha")
                .into_pixels(),
            [
                argb(90, 80, 70, 0x40),
                argb(120, 110, 100, 0),
                argb(30, 20, 10, 0x80),
                argb(60, 50, 40, 0),
            ]
        );
        // Alpha that is zero throughout leaves the picture clear, as `image`
        // read it, whatever the mask says.
        let clear = [1, 2, 3, 0, 4, 5, 6, 0];
        let file = icon(1, &[(2, 1, 32, bitmap(2, 1, 32, &[], &clear, &[0; 4]))]);
        assert_eq!(
            decode(&file, ROOMY)
                .expect("an icon without alpha")
                .into_pixels(),
            [argb(3, 2, 1, 0), argb(6, 5, 4, 0)]
        );
    }

    #[test]
    fn a_png_or_a_bitmap_on_its_own_is_not_an_icon() {
        let alone = png(4, 4, RED);
        let bitmap = include_bytes!("../../fixtures/bmp-24bit-13x7.bmp").as_slice();
        for bytes in [alone.as_slice(), bitmap] {
            assert!(!looks_like(bytes));
            assert_eq!(decode(bytes, ROOMY), Err(Unreadable::NotAPicture));
            assert_eq!(size(bytes), Err(Unreadable::NotAPicture));
            // Though either is a picture.
            assert!(crate::picture::decode(bytes, ROOMY).is_ok());
        }
    }

    #[test]
    fn a_lookalike_is_not_an_icon() {
        assert!(!looks_like(&[0, 0, 1, 0]));
        assert_eq!(decode(&[0, 0, 1, 0], ROOMY), Err(Unreadable::NotAPicture));
        assert!(!looks_like(&[0; 64]));
        let mut nothing = vec![0, 0, 1, 0, 1, 0];
        nothing.extend([0; 16]);
        assert!(
            !looks_like(&nothing),
            "an entry pointing into the directory"
        );
        let real = fixtures()[1].1;
        let changed = |at: usize, value: u8| {
            let mut bytes = real.to_vec();
            bytes[at] = value;
            bytes
        };
        assert!(looks_like(real));
        assert!(looks_like(&changed(2, 2)), "a cursor");
        assert!(!looks_like(&changed(0, 1)), "the reserved word");
        assert!(!looks_like(&changed(2, 3)), "a third kind of file");
        assert!(!looks_like(&changed(4, 0)), "no entries");
        let mut many = changed(4, 0x58);
        many[5] = 2;
        assert!(!looks_like(&many), "six hundred entries");
        assert!(!looks_like(&changed(10, 2)), "two colour planes");
        assert!(!looks_like(&changed(12, 3)), "three bits a pixel");
        let mut hotspot = changed(2, 2);
        hotspot[10] = 40;
        assert!(!looks_like(&hotspot), "a cursor's hotspot outside it");
        // The first entry reaching one byte past the end of the file still
        // looks like an icon, since only its header is asked, and reads as
        // one cut short.
        let longer = changed(14, real[14] + 1);
        assert!(looks_like(&longer));
        assert_eq!(decode(&longer, ROOMY), Err(Unreadable::Truncated));
    }

    #[test]
    fn an_entry_past_the_limits_is_refused_with_its_size() {
        let narrow = Limits {
            max_edge: 100,
            max_pixels: 10_000,
        };
        // A bitmap entry of nothing but its header.
        let file = icon(1, &[(200, 200, 32, info(200, 400, 32, 0, 0))]);
        assert_eq!(size(&file), Ok((200, 200)));
        assert_eq!(
            decode(&file, narrow),
            Err(Unreadable::TooLarge {
                width: 200,
                height: 200
            })
        );
        // A PNG entry of nothing but its header, larger than the directory
        // can say.
        let mut header = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        header.extend(300_u32.to_be_bytes());
        header.extend(300_u32.to_be_bytes());
        header.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let file = icon(1, &[(0, 0, 32, header)]);
        assert_eq!(size(&file), Ok((300, 300)));
        assert_eq!(
            decode(&file, narrow),
            Err(Unreadable::TooLarge {
                width: 300,
                height: 300
            })
        );
    }

    #[test]
    fn a_directory_that_disagrees_with_its_picture_is_damage() {
        let file = icon(1, &[(16, 16, 32, png(2, 2, RED))]);
        assert!(damaged(decode(&file, ROOMY)));
        assert!(damaged(size(&file)));
        let file = icon(
            1,
            &[(2, 1, 24, bitmap(2, 2, 24, &[], &colour_rows(2, 2), &[0; 8]))],
        );
        assert!(damaged(decode(&file, ROOMY)));
    }

    #[test]
    fn an_entry_ends_with_its_colours_or_with_its_mask() {
        let colours = colour_rows(2, 1);
        let opaque = drawn(2, 1, |x, y| colour(x, y, 255));
        let entry = |mask: &[u8]| icon(1, &[(2, 1, 24, bitmap(2, 1, 24, &[], &colours, mask))]);
        // Without a mask, which `image` accepted.
        assert_eq!(
            decode(&entry(&[]), ROOMY).expect("no mask").into_pixels(),
            opaque
        );
        // With more behind the mask than the mask, which is left alone.
        assert_eq!(
            decode(&entry(&[0; 9]), ROOMY).expect("more").into_pixels(),
            opaque
        );
        assert!(damaged(decode(&entry(&[0, 0]), ROOMY)));
        // A directory giving less than the colours take, though the file
        // holds them.
        let mut short = entry(&[0; 4]);
        short[14] -= 8;
        assert!(damaged(decode(&short, ROOMY)));
        // An entry starting inside the directory.
        let mut early = entry(&[0; 4]);
        early[18] = 6;
        assert!(damaged(decode(&early, ROOMY)));
    }

    #[test]
    fn an_icon_cut_short_is_refused() {
        for (name, bytes, side, ..) in fixtures() {
            let (entry, directory_end) = super::chosen(bytes).expect("a directory");
            let end = (entry.offset + entry.length) as usize;
            for cut in [
                0,
                3,
                5,
                6,
                10,
                directory_end - 1,
                directory_end,
                directory_end + 30,
                end / 2,
                end - 1,
            ] {
                let expected = if cut < 6 {
                    Unreadable::NotAPicture
                } else {
                    Unreadable::Truncated
                };
                assert_eq!(
                    decode(&bytes[..cut], ROOMY),
                    Err(expected),
                    "{name} cut at {cut}"
                );
            }
            // The headers are all there, so the size still is; and what is
            // cut from behind the entry that is read takes nothing from it.
            assert_eq!(size(&bytes[..end - 1]), Ok((side, side)), "{name}");
            assert!(decode(&bytes[..end], ROOMY).is_ok(), "{name}");
        }
    }

    #[test]
    fn flipped_bytes_are_refused_or_read_but_never_panic() {
        let mut corpus: Vec<Vec<u8>> = fixtures()
            .iter()
            .map(|fixture| fixture.1.to_vec())
            .collect();
        let masked_entry = bitmap(5, 3, 24, &[], &colour_rows(5, 3), &mask_rows(5, 3, masked));
        corpus.push(icon(1, &[(5, 3, 24, masked_entry)]));
        let indexed = bitmap(1, 1, 8, &[RED, GREEN], &[1, 0, 0, 0], &[0; 4]);
        corpus.push(icon(2, &[(2, 2, 32, png(2, 2, RED)), (1, 1, 8, indexed)]));
        for (seed, original) in corpus.iter().enumerate() {
            for copy in flipped(original, seed as u64 + 101, 300) {
                let _ = looks_like(&copy);
                let _ = size(&copy);
                if let Ok(picture) = decode(&copy, SMALL) {
                    let count = picture.width() as usize * picture.height() as usize;
                    assert_eq!(picture.pixels().len(), count);
                }
            }
        }
    }

    #[test]
    fn a_cursor_reads_as_an_icon_does() {
        // A cursor keeps its hotspot where an icon keeps its planes and
        // depth.
        let file = icon(2, &[(2, 2, 1, png(2, 2, GREEN))]);
        assert!(looks_like(&file));
        assert_eq!(
            decode(&file, ROOMY).expect("a cursor").into_pixels(),
            [GREEN; 4]
        );
    }

    #[test]
    fn indexed_entries_preserve_selection_png_alpha_and_bitmap_masks() {
        let mut corpus: Vec<Vec<u8>> = fixtures()
            .iter()
            .map(|fixture| fixture.1.to_vec())
            .collect();
        let rows = colour_rows(1_031, 3);
        let mask = mask_rows(1_031, 3, masked);
        corpus.push(icon(
            1,
            &[(0, 3, 24, bitmap(1_031, 3, 24, &[], &rows, &mask))],
        ));
        let colours = [
            10, 20, 30, 0x80, 40, 50, 60, 0, 70, 80, 90, 0x40, 100, 110, 120, 0xff,
        ];
        let mask = mask_rows(2, 2, |x, y| (x, y) == (1, 0));
        corpus.push(icon(
            1,
            &[(2, 2, 32, bitmap(2, 2, 32, &[], &colours, &mask))],
        ));
        corpus.push(icon(
            1,
            &[(
                2,
                1,
                32,
                bitmap(2, 1, 32, &[], &[1, 2, 3, 0, 4, 5, 6, 0], &[0; 4]),
            )],
        ));
        corpus.push(icon(
            1,
            &[(
                5,
                1,
                4,
                bitmap(
                    5,
                    1,
                    4,
                    &[RED, GREEN, BLUE],
                    &[0x12, 0x01, 0x20, 0],
                    &[0x48, 0, 0, 0],
                ),
            )],
        ));
        let mut rle = info(3, 2, 8, 1, 2);
        rle.extend(palette(&[RED, GREEN]));
        rle.extend([1, 1, 0, 1, 0x40, 0, 0, 0]);
        corpus.push(icon(1, &[(3, 1, 8, rle)]));
        // The deepest entry wins; tied deepest entries use the same order
        // as the memory reader, including when their contents are PNG.
        corpus.push(icon(
            1,
            &[(2, 2, 32, png(2, 2, RED)), (2, 2, 32, png(2, 2, BLUE))],
        ));
        corpus.push(icon(2, &[(2, 2, 1, png(2, 2, GREEN))]));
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
            for cut in [0, 5, 21, bytes.len() - 1] {
                assert_eq!(
                    super::decode_indexed(&bytes[..cut], ROOMY, &scratch).err(),
                    decode(&bytes[..cut], ROOMY).err()
                );
            }
        }
        let scratch = super::Scratch::for_test();
        let colours = colour_rows(2, 1);
        for mask in [vec![], vec![0; 2], vec![0; 9]] {
            let bytes = icon(1, &[(2, 1, 24, bitmap(2, 1, 24, &[], &colours, &mask))]);
            assert_eq!(
                super::decode_indexed(&bytes, ROOMY, &scratch).err(),
                decode(&bytes, ROOMY).err()
            );
        }
    }
}
