//! GIF decoder: decode() returns the first frame; animation() composes every frame as standalone
//! pictures. Frames are patches governed by the previous frame's disposal: clear zeroes the
//! rectangle to transparent (matching browsers), restore reverts what it covered.

use super::scratch::{Raster, Scratch};
use super::{argb, canvas, check, finished, memory, Limits, Picture, Unreadable};

use std::io::{self, BufReader, Read};

/// What a frame with no delay of its own is shown for. Browsers settled on
/// this decades ago and files still rely on it.
pub const DEFAULT_DELAY_MS: u32 = 100;

#[derive(Clone, Debug)]
pub struct Animation {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Picture>,
    /// How long each frame stands, in milliseconds, one per frame.
    pub delays: Vec<u32>,
}

impl Animation {
    pub fn duration(&self) -> u64 {
        self.delays.iter().map(|delay| u64::from(*delay)).sum()
    }
}

pub fn size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    if !bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a") {
        return Err(Unreadable::NotAPicture);
    }
    let screen = bytes.get(6..10).ok_or(Unreadable::Truncated)?;
    Ok((
        u32::from(u16::from_le_bytes([screen[0], screen[1]])),
        u32::from(u16::from_le_bytes([screen[2], screen[3]])),
    ))
}

pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    first_picture(&mut io::Cursor::new(bytes), limits)
}

/// Reads the first composed frame without retaining a full screen or patch
/// of decoded pixels in memory.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &Scratch,
) -> Result<Raster, Unreadable> {
    let mut reader = io::Cursor::new(bytes);
    let (width, height, global_palette) = read_header(&mut reader, limits)?;
    let screen = Raster::new(width, height, 0, scratch)?;
    let mut pending = Control::default();
    loop {
        match required_byte(&mut reader)? {
            0x3b => return Err(Unreadable::Damaged("it carries no pictures".to_owned())),
            0x21 => {
                let label = required_byte(&mut reader)?;
                let mut blocks = Blocks::new(&mut reader);
                let mut head = [0; 4];
                let mut count = 0;
                for value in &mut head {
                    if let Some(byte) = blocks.next()? {
                        *value = byte;
                        count += 1;
                    } else {
                        break;
                    }
                }
                blocks.finish()?;
                if label == 0xf9 && count == head.len() {
                    pending = Control::parse(&head);
                }
            }
            0x2c => {
                let (area, palette, flags) =
                    read_image_header(&mut reader, &global_palette, limits)?;
                let minimum_code = required_byte(&mut reader)?;
                let mut compressed = Blocks::new(&mut reader);
                let pixels = area.width as usize * area.height as usize;
                let interlaced = flags & 0x40 != 0;
                let passes = [(0, 8), (4, 8), (2, 4), (1, 2)];
                let (mut x, mut row, mut pass) = (0, 0, 0);
                let mut line = [0; 1_024];
                let mut filled = 0;
                expand_into(&mut compressed, minimum_code, pixels, |index| {
                    // The first frame is drawn over a clear canvas, so a
                    // transparent index leaves precisely this zero behind.
                    line[filled] = if pending.transparent == Some(index) {
                        0
                    } else {
                        palette.get(usize::from(index)).copied().unwrap_or(0)
                    };
                    filled += 1;
                    x += 1;
                    if filled == line.len() || x == area.width {
                        let (column, y) = (area.left + x - filled as u32, area.top + row);
                        if column < width && y < height {
                            let count = filled.min((width - column) as usize);
                            screen.write_span(y, column, &line[..count])?;
                        }
                        filled = 0;
                    }
                    if x == area.width {
                        x = 0;
                        if interlaced {
                            row += passes[pass].1;
                            while row >= area.height && pass + 1 < passes.len() {
                                pass += 1;
                                row = passes[pass].0;
                            }
                        } else {
                            row += 1;
                        }
                    }
                    Ok(())
                })?;
                compressed.finish()?;
                return Ok(screen);
            }
            0x00 => {}
            other => {
                return Err(Unreadable::Damaged(format!(
                    "it carries a block of kind {other:#04x}, which the format has no meaning for"
                )))
            }
        }
    }
}

/// Read only the first frame from a stream using fixed extension/sub-block storage, buffering small
/// reads and padding within still_limit (read-ahead bounded by still_limit plus one buffer); later
/// frames are not decoded.
pub fn decode_reader(
    reader: &mut impl Read,
    limits: Limits,
    still_limit: u64,
) -> Result<Picture, Unreadable> {
    let mut reader = BufReader::new(reader.take(still_limit));
    let picture = first_picture(&mut reader, limits);
    // An incomplete read at the budget boundary is a size refusal. Account
    // for buffered bytes so read-ahead cannot turn an earlier damaged header
    // or a short file into a size refusal.
    if matches!(
        picture,
        Err(Unreadable::NotAPicture | Unreadable::Truncated)
    ) && reader.get_ref().limit() == 0
        && reader.buffer().is_empty()
    {
        return Err(Unreadable::TooManyBytes { limit: still_limit });
    }
    picture
}

fn first_picture(reader: &mut impl Read, limits: Limits) -> Result<Picture, Unreadable> {
    let mut first = None;
    read_from(reader, limits, |picture, _| {
        first = Some(picture);
        false
    })?;
    first.ok_or_else(|| Unreadable::Damaged("it carries no pictures".to_owned()))
}

/// Decode up to max_frames composed frames (still GIFs yield 1 frame); truncates without error at
/// max_frames to bound full-frame memory, which callers detect by counting.
pub fn animation(bytes: &[u8], limits: Limits, max_frames: usize) -> Result<Animation, Unreadable> {
    let mut frames = Vec::new();
    let mut delays = Vec::new();
    let (width, height) = read(bytes, limits, |picture, delay| {
        frames.push(picture);
        delays.push(delay);
        frames.len() < max_frames
    })?;
    if frames.is_empty() {
        return Err(Unreadable::Damaged("it carries no pictures".to_owned()));
    }
    Ok(Animation {
        width,
        height,
        frames,
        delays,
    })
}

fn read(
    bytes: &[u8],
    limits: Limits,
    each: impl FnMut(Picture, u32) -> bool,
) -> Result<(u32, u32), Unreadable> {
    read_from(&mut io::Cursor::new(bytes), limits, each)
}

fn read_from(
    reader: &mut impl Read,
    limits: Limits,
    mut each: impl FnMut(Picture, u32) -> bool,
) -> Result<(u32, u32), Unreadable> {
    let mut decoder = Decoder::new(reader, limits)?;
    let size = decoder.size();
    while let Some((picture, delay)) = decoder.next_frame()? {
        if !each(picture, delay) {
            break;
        }
    }
    Ok(size)
}

/// A GIF stream, holding only its current compositing screen and one patch.
/// No frame count or pixel budget is imposed beyond the caller's format limits.
pub struct Decoder<R> {
    reader: R,
    limits: Limits,
    global_palette: Vec<u32>,
    screen: Screen,
    drawn: usize,
    ended: bool,
}

impl<R> std::fmt::Debug for Decoder<R> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("GifDecoder")
            .field("drawn", &self.drawn)
            .finish_non_exhaustive()
    }
}

impl<R: Read> Decoder<R> {
    /// Start at a GIF header. The screen and the frame composed on it are
    /// admitted against the free memory before either is allocated.
    pub fn new(mut reader: R, limits: Limits) -> Result<Self, Unreadable> {
        let (width, height, global_palette) = read_header(&mut reader, limits)?;
        memory::admit(
            Some((width, height)),
            memory::pixels(width, height).saturating_mul(memory::GIF_SCREEN),
        )?;
        let screen = Screen {
            width,
            height,
            pixels: canvas(width, height, 0)?,
        };
        Ok(Self {
            reader,
            limits,
            global_palette,
            screen,
            drawn: 0,
            ended: false,
        })
    }

    /// Heap storage retained between frames, excluding the caller's input
    /// reader and temporary frame decoding allocations.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        (self.screen.pixels.capacity() + self.global_palette.capacity())
            * std::mem::size_of::<u32>()
    }

    pub fn size(&self) -> (u32, u32) {
        (self.screen.width, self.screen.height)
    }

    /// Compose exactly the next frame, applying its disposal before continuing.
    pub fn next_frame(&mut self) -> Result<Option<(Picture, u32)>, Unreadable> {
        if self.ended {
            return Ok(None);
        }
        let reader = &mut self.reader;
        let mut pending: Option<Control> = None;
        loop {
            let Some(kind) = byte(reader)? else {
                self.ended = true;
                return if self.drawn == 0 {
                    Err(Unreadable::Truncated)
                } else {
                    Ok(None)
                };
            };
            match kind {
                0x3b => {
                    self.ended = true;
                    return if self.drawn == 0 {
                        Err(Unreadable::Damaged("it carries no pictures".to_owned()))
                    } else {
                        Ok(None)
                    };
                }
                0x21 => {
                    let label = required_byte(reader)?;
                    let mut blocks = Blocks::new(reader);
                    let mut head = Vec::new();
                    for _ in 0..4 {
                        if let Some(byte) = blocks.next()? {
                            head.push(byte);
                        } else {
                            break;
                        }
                    }
                    blocks.finish()?;
                    if label == 0xf9 && head.len() >= 4 {
                        pending = Some(Control::parse(&head));
                    }
                }
                0x2c => {
                    let control = pending.take().unwrap_or_default();
                    let patch = read_image(reader, &self.global_palette, self.limits)?;
                    let kept = if control.disposal == 3 {
                        Some(self.screen.copy(&patch.area)?)
                    } else {
                        None
                    };
                    self.screen.draw(&patch, control.transparent);
                    self.drawn += 1;
                    let size = (self.screen.width, self.screen.height);
                    let frame = memory::copy(&self.screen.pixels, Some(size))?;
                    let frame = finished(size.0, size.1, frame)?;
                    let delay = if control.delay_ms == 0 {
                        DEFAULT_DELAY_MS
                    } else {
                        control.delay_ms
                    };
                    match (control.disposal, kept) {
                        (2, _) => self.screen.clear(&patch.area),
                        (3, Some(kept)) => self.screen.put_back(&patch.area, &kept),
                        _ => {}
                    }
                    return Ok(Some((frame, delay)));
                }
                0x00 => {}
                other => {
                    return Err(Unreadable::Damaged(
                        format!(
                    "it carries a block of kind {other:#04x}, which the format has no meaning for"),
                    ))
                }
            }
        }
    }
}

struct Screen {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Area {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

struct Patch {
    area: Area,
    palette: Vec<u32>,
    indices: Vec<u8>,
}

impl Screen {
    /// The rows `area` covers, clipped to the screen: where each starts on
    /// the screen, where it starts in the patch, and how many pixels of it
    /// the screen holds.
    fn rows(&self, area: &Area) -> impl Iterator<Item = (usize, usize, usize)> {
        let (width, height, area) = (self.width as usize, self.height as usize, *area);
        let (left, top) = (area.left as usize, area.top as usize);
        let count = (area.width as usize).min(width.saturating_sub(left));
        (0..area.height as usize)
            .take_while(move |row| top + row < height)
            .filter(move |_| count > 0)
            .map(move |row| ((top + row) * width + left, row * area.width as usize, count))
    }

    fn draw(&mut self, patch: &Patch, transparent: Option<u8>) {
        for (on_screen, inside, count) in self.rows(&patch.area) {
            let indices = &patch.indices[inside..inside + count];
            for (pixel, index) in self.pixels[on_screen..on_screen + count]
                .iter_mut()
                .zip(indices)
            {
                if transparent != Some(*index) {
                    *pixel = patch.palette.get(usize::from(*index)).copied().unwrap_or(0);
                }
            }
        }
    }

    fn copy(&self, area: &Area) -> Result<Vec<u32>, Unreadable> {
        let mut kept = Vec::new();
        let count = self.rows(area).map(|(_, _, count)| count).sum();
        memory::reserve(&mut kept, count, Some((area.width, area.height)))?;
        for (on_screen, _, count) in self.rows(area) {
            kept.extend_from_slice(&self.pixels[on_screen..on_screen + count]);
        }
        Ok(kept)
    }

    fn put_back(&mut self, area: &Area, kept: &[u32]) {
        let mut from = 0;
        for (on_screen, _, count) in self.rows(area) {
            self.pixels[on_screen..on_screen + count].copy_from_slice(&kept[from..from + count]);
            from += count;
        }
    }

    fn clear(&mut self, area: &Area) {
        for (on_screen, _, count) in self.rows(area) {
            self.pixels[on_screen..on_screen + count].fill(0);
        }
    }
}

/// What a graphic control extension says about the frame after it.
#[derive(Clone, Copy, Debug, Default)]
struct Control {
    /// 0 and 1 leave the frame standing, 2 clears it, 3 puts back what was
    /// there before it.
    disposal: u8,
    delay_ms: u32,
    transparent: Option<u8>,
}

impl Control {
    fn parse(blocks: &[u8]) -> Self {
        let flags = blocks[0];
        Self {
            disposal: (flags >> 2) & 0x07,
            delay_ms: u32::from(u16::from_le_bytes([blocks[1], blocks[2]])) * 10,
            transparent: (flags & 0x01 != 0).then_some(blocks[3]),
        }
    }
}

fn read_error(error: io::Error) -> Unreadable {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        Unreadable::Truncated
    } else {
        Unreadable::Damaged(format!("it could not be read: {error}"))
    }
}

fn byte(reader: &mut impl Read) -> Result<Option<u8>, Unreadable> {
    let mut value = [0];
    match reader.read_exact(&mut value) {
        Ok(()) => Ok(Some(value[0])),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(read_error(error)),
    }
}

fn required_byte(reader: &mut impl Read) -> Result<u8, Unreadable> {
    byte(reader)?.ok_or(Unreadable::Truncated)
}

fn read_header(reader: &mut impl Read, limits: Limits) -> Result<(u32, u32, Vec<u32>), Unreadable> {
    let mut header = [0; 13];
    if let Err(error) = reader.read_exact(&mut header[..6]) {
        return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
            Unreadable::NotAPicture
        } else {
            read_error(error)
        });
    }
    if &header[..6] != b"GIF87a" && &header[..6] != b"GIF89a" {
        return Err(Unreadable::NotAPicture);
    }
    reader.read_exact(&mut header[6..10]).map_err(read_error)?;
    let (width, height) = size(&header)?;
    check(width, height, limits)?;
    reader.read_exact(&mut header[10..]).map_err(read_error)?;
    let flags = header[10];
    let palette = if flags & 0x80 != 0 {
        read_palette(reader, 1usize << ((flags & 0x07) + 1))?
    } else {
        Vec::new()
    };
    Ok((width, height, palette))
}

fn read_palette(reader: &mut impl Read, entries: usize) -> Result<Vec<u32>, Unreadable> {
    let mut table = [0; 768];
    let table = &mut table[..entries * 3];
    reader.read_exact(table).map_err(read_error)?;
    Ok(table
        .as_chunks::<3>()
        .0
        .iter()
        .map(|colour| argb(colour[0], colour[1], colour[2], 0xff))
        .collect())
}

/// A GIF data stream, retaining at most one format-bounded sub-block.
struct Blocks<'a, R> {
    reader: &'a mut R,
    data: [u8; 255],
    at: usize,
    length: usize,
    ended: bool,
}

impl<'a, R: Read> Blocks<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader,
            data: [0; 255],
            at: 0,
            length: 0,
            ended: false,
        }
    }

    fn next(&mut self) -> Result<Option<u8>, Unreadable> {
        if self.ended {
            return Ok(None);
        }
        if self.at == self.length {
            self.length = usize::from(required_byte(self.reader)?);
            self.at = 0;
            if self.length == 0 {
                self.ended = true;
                return Ok(None);
            }
            self.reader
                .read_exact(&mut self.data[..self.length])
                .map_err(read_error)?;
        }
        let value = self.data[self.at];
        self.at += 1;
        Ok(Some(value))
    }

    fn finish(&mut self) -> Result<(), Unreadable> {
        while !self.ended {
            self.at = self.length;
            self.next()?;
        }
        Ok(())
    }
}

fn read_image(
    reader: &mut impl Read,
    global_palette: &[u32],
    limits: Limits,
) -> Result<Patch, Unreadable> {
    let (area, palette, flags) = read_image_header(reader, global_palette, limits)?;
    let minimum_code = required_byte(reader)?;
    let mut compressed = Blocks::new(reader);
    let size = Some((area.width, area.height));
    let pixels = area.width as usize * area.height as usize;
    let mut indices = expand(&mut compressed, minimum_code, pixels, size)?;
    compressed.finish()?;
    if flags & 0x40 != 0 {
        indices = deinterlaced(&indices, area.width as usize, area.height as usize, size)?;
    }
    Ok(Patch {
        area,
        palette,
        indices,
    })
}

fn read_image_header(
    reader: &mut impl Read,
    global_palette: &[u32],
    limits: Limits,
) -> Result<(Area, Vec<u32>, u8), Unreadable> {
    let mut descriptor = [0; 9];
    reader.read_exact(&mut descriptor).map_err(read_error)?;
    let field = |index: usize| {
        u32::from(u16::from_le_bytes([
            descriptor[index * 2],
            descriptor[index * 2 + 1],
        ]))
    };
    let area = Area {
        left: field(0),
        top: field(1),
        width: field(2),
        height: field(3),
    };
    let flags = descriptor[8];
    check(area.width, area.height, limits)?;
    let palette = if flags & 0x80 != 0 {
        let entries = 1usize << ((flags & 0x07) + 1);
        read_palette(reader, entries)?
    } else {
        global_palette.to_vec()
    };
    if palette.is_empty() {
        return Err(Unreadable::Damaged(
            "a picture in it has no colours to draw with".to_owned(),
        ));
    }
    Ok((area, palette, flags))
}

/// Reorder GIF interlaced rows from its four passes: every 8th row from 0, every 8th from 4, every
/// 4th from 2, then the remaining odd rows.
fn deinterlaced(
    indices: &[u8],
    width: usize,
    height: usize,
    size: Option<(u32, u32)>,
) -> Result<Vec<u8>, Unreadable> {
    let mut ordered = Vec::new();
    memory::reserve(&mut ordered, indices.len(), size)?;
    ordered.resize(indices.len(), 0);
    let mut source = 0;
    for (first, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        for row in (first..height).step_by(step) {
            ordered[row * width..(row + 1) * width]
                .copy_from_slice(&indices[source * width..(source + 1) * width]);
            source += 1;
        }
    }
    Ok(ordered)
}

/// GIF LZW decompressor: dictionary starts with literals plus clear/end codes, grows by 1 per code
/// (widening at powers of two), and resets on clear. Truncated data keeps decoded pixels and fills
/// the rest with colour index 0, matching browsers.
fn expand(
    compressed: &mut Blocks<'_, impl Read>,
    minimum_code: u8,
    pixels: usize,
    size: Option<(u32, u32)>,
) -> Result<Vec<u8>, Unreadable> {
    clear_code(minimum_code)?;
    let mut out = Vec::new();
    memory::reserve(&mut out, pixels, size)?;
    expand_into(compressed, minimum_code, pixels, |index| {
        out.push(index);
        Ok(())
    })?;
    Ok(out)
}

fn expand_into(
    compressed: &mut Blocks<'_, impl Read>,
    minimum_code: u8,
    pixels: usize,
    mut emit: impl FnMut(u8) -> Result<(), Unreadable>,
) -> Result<(), Unreadable> {
    let clear = clear_code(minimum_code)?;
    let end = clear + 1;
    let mut dictionary: Vec<(u16, u8)> = Vec::with_capacity(4_096);
    let reset = |dictionary: &mut Vec<(u16, u8)>| {
        dictionary.clear();
        // Every literal stands for itself; the two control codes stand for
        // nothing and are never followed.
        for index in 0..=(clear + 1) {
            dictionary.push((u16::MAX, index as u8));
        }
    };
    reset(&mut dictionary);

    let mut written = 0;
    let mut sequence: Vec<u8> = Vec::new();
    let mut width = u32::from(minimum_code) + 1;
    let mut previous: Option<u16> = None;
    let mut bits = 0u32;
    let mut held = 0u32;
    'codes: while written < pixels {
        while held < width {
            let Some(byte) = compressed.next()? else {
                break 'codes;
            };
            bits |= u32::from(byte) << held;
            held += 8;
        }
        let code = (bits & ((1 << width) - 1)) as u16;
        bits >>= width;
        held -= width;

        if code == clear {
            reset(&mut dictionary);
            width = u32::from(minimum_code) + 1;
            previous = None;
            continue;
        }
        if code == end {
            break;
        }
        sequence.clear();
        if usize::from(code) < dictionary.len() {
            unroll_into(&dictionary, code, &mut sequence);
        } else if let Some(earlier) = previous.filter(|_| usize::from(code) == dictionary.len()) {
            // The one self-referring case the format allows: a code for the
            // entry that is being defined by this very code.
            unroll_into(&dictionary, earlier, &mut sequence);
            sequence.push(sequence[0]);
        } else {
            return Err(Unreadable::Damaged(
                "a picture in it uses a code it never defined".to_owned(),
            ));
        }
        if sequence.is_empty() {
            return Err(Unreadable::Damaged(
                "a picture in it names an entry that stands for nothing".to_owned(),
            ));
        }
        let room = pixels - written;
        for index in &sequence[..sequence.len().min(room)] {
            emit(*index)?;
            written += 1;
        }
        if let Some(earlier) = previous {
            if dictionary.len() < 4_096 {
                dictionary.push((earlier, sequence[0]));
                if dictionary.len() == (1usize << width) && width < 12 {
                    width += 1;
                }
            }
        }
        previous = Some(code);
    }
    for _ in written..pixels {
        emit(0)?;
    }
    Ok(())
}

fn clear_code(minimum_code: u8) -> Result<u16, Unreadable> {
    if !(2..=11).contains(&minimum_code) {
        return Err(Unreadable::Damaged(
            "a picture in it names a code size the format has no room for".to_owned(),
        ));
    }
    Ok(1u16 << minimum_code)
}

fn unroll_into(dictionary: &[(u16, u8)], code: u16, sequence: &mut Vec<u8>) {
    let start = sequence.len();
    let mut at = code;
    // Every chain is shorter than the dictionary, so this cannot run away even
    // on a file that lies.
    for _ in 0..=dictionary.len() {
        let Some((previous, byte)) = dictionary.get(usize::from(at)).copied() else {
            break;
        };
        sequence.push(byte);
        if previous == u16::MAX {
            break;
        }
        at = previous;
    }
    sequence[start..].reverse();
}

#[cfg(test)]
mod tests {
    use super::{animation, decode, size, Decoder, Unreadable, DEFAULT_DELAY_MS};
    use crate::picture::Limits;

    const LIMITS: Limits = Limits {
        max_edge: 8_192,
        max_pixels: 16_000_000,
    };

    /// Emit a legal uncompressed GIF LZW stream (one literal per pixel) that grows the dictionary
    /// and widens code widths identically to a real encoder.
    fn compress(indices: &[u8], minimum_code: u8) -> Vec<u8> {
        let clear = 1u16 << minimum_code;
        let end = clear + 1;
        let mut width = u32::from(minimum_code) + 1;
        let mut entries = usize::from(clear) + 2;
        let mut bits = 0u32;
        let mut held = 0u32;
        let mut out = Vec::new();
        let push = |code: u16, width: u32, bits: &mut u32, held: &mut u32, out: &mut Vec<u8>| {
            *bits |= u32::from(code) << *held;
            *held += width;
            while *held >= 8 {
                out.push((*bits & 0xff) as u8);
                *bits >>= 8;
                *held -= 8;
            }
        };
        push(clear, width, &mut bits, &mut held, &mut out);
        for (position, index) in indices.iter().enumerate() {
            push(u16::from(*index), width, &mut bits, &mut held, &mut out);
            if position > 0 {
                entries += 1;
                if entries == (1usize << width) && width < 12 {
                    width += 1;
                }
            }
        }
        push(end, width, &mut bits, &mut held, &mut out);
        if held > 0 {
            out.push((bits & 0xff) as u8);
        }
        out
    }

    /// One frame: a graphic control naming `flags`, a forty-millisecond
    /// delay and index three as the transparent one, then a picture of
    /// `indices` at `area`.
    fn frame(file: &mut Vec<u8>, area: [u16; 4], indices: &[u8], flags: u8, interlaced: bool) {
        file.extend_from_slice(&[0x21, 0xf9, 4, flags, 4, 0, 3, 0]);
        file.push(0x2c);
        for value in area {
            file.extend_from_slice(&value.to_le_bytes());
        }
        file.push(if interlaced { 0x40 } else { 0 });
        file.push(2);
        let compressed = compress(indices, 2);
        for chunk in compressed.chunks(255) {
            file.push(chunk.len() as u8);
            file.extend_from_slice(chunk);
        }
        file.push(0);
    }

    fn screen(width: u16, height: u16) -> Vec<u8> {
        let mut file = Vec::from(*b"GIF89a");
        file.extend_from_slice(&width.to_le_bytes());
        file.extend_from_slice(&height.to_le_bytes());
        // A global table of four colours, no background, no aspect.
        file.extend_from_slice(&[0x80 | 0x01, 0, 0]);
        for colour in PALETTE {
            file.extend_from_slice(&colour);
        }
        file
    }

    /// A whole GIF file carrying one picture of these indices, or two with the
    /// colours of the second moved along by one.
    fn gif(width: u16, height: u16, indices: &[u8], animated: bool) -> Vec<u8> {
        let mut file = screen(width, height);
        frame(&mut file, [0, 0, width, height], indices, 0, false);
        if animated {
            let shifted: Vec<u8> = indices.iter().map(|index| (index + 1) % 4).collect();
            frame(&mut file, [0, 0, width, height], &shifted, 0, false);
        }
        file.push(0x3b);
        file
    }

    const PALETTE: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    const RED: u32 = 0xffff_0000;
    const GREEN: u32 = 0xff00_ff00;
    const BLUE: u32 = 0xff00_00ff;
    const WHITE: u32 = 0xffff_ffff;

    #[test]
    fn a_still_picture_comes_back_pixel_for_pixel() {
        let indices = [0u8, 1, 2, 3, 3, 2, 1, 0, 0, 0, 1, 1];
        let file = gif(4, 3, &indices, false);
        assert_eq!(size(&file), Ok((4, 3)));
        let picture = decode(&file, LIMITS).expect("a GIF reads");
        assert_eq!((picture.width(), picture.height()), (4, 3));
        assert_eq!(picture.pixel(0, 0), RED);
        assert_eq!(picture.pixel(1, 0), GREEN);
        assert_eq!(picture.pixel(3, 0), WHITE);
        assert_eq!(picture.pixel(0, 2), RED);
        assert_eq!(picture.pixel(3, 1), RED);
        let film = animation(&file, LIMITS, 100).expect("and as a film");
        assert_eq!(film.frames.len(), 1, "a still is a film of one frame");
        assert_eq!(film.frames[0], picture);
    }

    #[test]
    fn retained_storage_counts_the_compositing_screen_and_global_palette() {
        let file = gif(2, 2, &[0, 1, 2, 3], true);
        let mut decoder = Decoder::new(std::io::Cursor::new(&file), LIMITS).unwrap();
        let expected = (decoder.screen.pixels.capacity() + decoder.global_palette.capacity()) * 4;
        assert_eq!(decoder.retained_bytes(), expected);
        assert!(decoder.retained_bytes() >= (4 + 4) * 4);
        let frame = decoder.next_frame().unwrap().unwrap().0;
        assert_eq!(
            decoder.retained_bytes(),
            expected,
            "returned frames have a different owner"
        );
        drop(frame);
        assert_eq!(decoder.retained_bytes(), expected);
    }

    #[test]
    fn an_animated_picture_is_a_film_of_several_frames() {
        let file = gif(2, 2, &[0, 1, 2, 3], true);
        let film = animation(&file, LIMITS, 100).expect("a GIF reads");
        assert_eq!(film.frames.len(), 2);
        assert_eq!(film.delays, vec![40, 40], "and each frame is timed");
        assert_eq!(film.duration(), 80);
        assert_eq!(film.frames[0].pixel(0, 0), RED);
        assert_eq!(
            film.frames[1].pixel(0, 0),
            GREEN,
            "the second frame moved the colours along"
        );
        assert_eq!(decode(&file, LIMITS).expect("a still"), film.frames[0]);
        assert_eq!(animation(&file, LIMITS, 1).expect("cut").frames.len(), 1);
    }

    #[test]
    fn a_frame_without_a_delay_of_its_own_stands_as_long_as_browsers_show_it() {
        let mut file = screen(1, 1);
        file.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2]);
        let compressed = compress(&[2], 2);
        file.push(compressed.len() as u8);
        file.extend_from_slice(&compressed);
        file.extend_from_slice(&[0, 0x3b]);
        let film = animation(&file, LIMITS, 10).expect("a GIF reads");
        assert_eq!(film.delays, vec![DEFAULT_DELAY_MS]);
        assert_eq!(film.frames[0].pixel(0, 0), BLUE);
    }

    #[test]
    fn a_frame_that_says_nothing_about_a_pixel_leaves_the_one_before_it_showing() {
        // Two frames where the second is transparent everywhere: composing is
        // what makes the second frame a whole picture rather than a hole.
        let mut file = screen(2, 1);
        frame(&mut file, [0, 0, 2, 1], &[0, 1], 0, false);
        // Index three is the transparent one, so this frame says nothing at
        // all about either pixel.
        file.extend_from_slice(&[0x21, 0xf9, 4, 0x01, 4, 0, 3, 0]);
        file.extend_from_slice(&[0x2c, 0, 0, 0, 0, 2, 0, 1, 0, 0, 2]);
        let compressed = compress(&[3, 3], 2);
        file.push(compressed.len() as u8);
        file.extend_from_slice(&compressed);
        file.extend_from_slice(&[0, 0x3b]);
        let film = animation(&file, LIMITS, 10).expect("a GIF reads");
        assert_eq!(film.frames.len(), 2);
        assert_eq!(
            film.frames[1].pixel(0, 0),
            RED,
            "the first frame shows through"
        );
        assert_eq!(film.frames[1].pixel(1, 0), GREEN);
    }

    #[test]
    fn a_cleared_frame_clears_only_its_own_rectangle() {
        // A whole red screen, then a green patch in the corner that clears
        // itself, then a blue patch elsewhere: the third frame shows the red
        // screen with the corner clear and the blue patch on top.
        let mut file = screen(3, 2);
        frame(&mut file, [0, 0, 3, 2], &[0; 6], 0, false);
        frame(&mut file, [0, 0, 1, 1], &[1], 2 << 2, false);
        frame(&mut file, [2, 1, 1, 1], &[2], 0, false);
        file.push(0x3b);
        let film = animation(&file, LIMITS, 10).expect("a GIF reads");
        assert_eq!(film.frames[1].pixel(0, 0), GREEN);
        assert_eq!(film.frames[2].pixel(0, 0), 0, "the patch cleared itself");
        assert_eq!(film.frames[2].pixel(1, 0), RED, "and nothing else");
        assert_eq!(film.frames[2].pixel(2, 1), BLUE);
    }

    #[test]
    fn a_restoring_frame_puts_back_what_it_covered() {
        // Red background, then a self-clearing white patch (disposal 2), then a restoring green
        // patch (disposal 3): after frame 3, the screen must revert to the post-clear state (red
        // with cleared corner), not frame 2's white.
        let mut file = screen(2, 1);
        frame(&mut file, [0, 0, 2, 1], &[0, 0], 0, false);
        frame(&mut file, [0, 0, 1, 1], &[3], 2 << 2, false);
        frame(&mut file, [0, 0, 2, 1], &[1, 1], 3 << 2, false);
        frame(&mut file, [1, 0, 1, 1], &[2], 0, false);
        file.push(0x3b);
        let film = animation(&file, LIMITS, 10).expect("a GIF reads");
        assert_eq!(film.frames[2].pixel(0, 0), GREEN);
        assert_eq!(film.frames[3].pixel(0, 0), 0);
        assert_eq!(film.frames[3].pixel(1, 0), BLUE);
    }

    #[test]
    fn an_interlaced_picture_reads_its_rows_in_order() {
        // Ten rows of one pixel, row r coloured r mod 4, sent in the order
        // the four interlace passes send them.
        let rows: Vec<u8> = (0..10).map(|row| (row % 4) as u8).collect();
        let mut sent = Vec::new();
        for (first, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
            for row in (first..10).step_by(step) {
                sent.push(rows[row]);
            }
        }
        let mut file = screen(1, 10);
        frame(&mut file, [0, 0, 1, 10], &sent, 0, true);
        file.push(0x3b);
        let picture = decode(&file, LIMITS).expect("a GIF reads");
        let colours = [RED, GREEN, BLUE, WHITE];
        for (row, index) in rows.iter().enumerate() {
            assert_eq!(picture.pixel(0, row as i32), colours[usize::from(*index)]);
        }
    }

    #[test]
    fn a_frame_reaching_past_the_screen_is_drawn_as_far_as_the_screen_goes() {
        let mut file = screen(2, 2);
        frame(&mut file, [1, 1, 2, 2], &[2, 2, 2, 2], 0, false);
        file.push(0x3b);
        let picture = decode(&file, LIMITS).expect("a GIF reads");
        assert_eq!(picture.pixel(1, 1), BLUE);
        assert_eq!(picture.pixel(0, 0), 0);
    }

    #[test]
    fn what_is_not_a_gif_is_refused_rather_than_guessed_at() {
        assert_eq!(decode(&[], LIMITS), Err(Unreadable::NotAPicture));
        assert_eq!(decode(b"GIF89", LIMITS), Err(Unreadable::NotAPicture));
        assert_eq!(
            decode(b"not a picture at all, honestly", LIMITS),
            Err(Unreadable::NotAPicture)
        );
        let file = gif(4, 3, &[0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3], false);
        // Cut off before any picture: refused rather than answered with an
        // empty film.
        assert_eq!(decode(&file[..14], LIMITS), Err(Unreadable::Truncated));
        for cut in 0..file.len() - 1 {
            let _ = decode(&file[..cut], LIMITS);
        }
        let mut huge = file.clone();
        huge[6..10].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(
            decode(&huge, LIMITS),
            Err(Unreadable::TooLarge {
                width: 65_535,
                height: 65_535
            })
        );
    }

    #[test]
    fn a_picture_whose_data_stops_early_keeps_what_it_said() {
        let mut file = screen(4, 1);
        file.extend_from_slice(&[0x2c, 0, 0, 0, 0, 4, 0, 1, 0, 0, 2]);
        let compressed = compress(&[1, 1, 1, 1], 2);
        // The clear code and the first pixel, and the data ends.
        file.push(1);
        file.extend_from_slice(&compressed[..1]);
        file.extend_from_slice(&[0, 0x3b]);
        let picture = decode(&file, LIMITS).expect("a GIF reads");
        assert_eq!(picture.pixel(0, 0), GREEN);
        assert_eq!(picture.pixel(3, 0), RED, "the rest is the first colour");
    }

    #[test]
    fn damaged_files_are_refused_and_never_panic() {
        let file = gif(
            5,
            4,
            &[0, 1, 2, 3, 3, 2, 1, 0, 0, 1, 2, 3, 3, 2, 1, 0, 1, 1, 2, 2],
            true,
        );
        let mut state = 0x9e37_79b9_u32;
        for _ in 0..500 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let mut damaged = file.clone();
            let at = state as usize % damaged.len();
            damaged[at] ^= (state >> 24) as u8 | 1;
            let _ = animation(&damaged, LIMITS, 10);
        }
    }

    #[test]
    fn indexed_first_frame_preserves_interlace_palettes_clipping_and_short_data() {
        let same = |bytes: &[u8]| {
            let scratch = super::Scratch::for_test();
            match (
                decode(bytes, LIMITS),
                super::decode_indexed(bytes, LIMITS, &scratch),
            ) {
                (Ok(memory), Ok(stored)) => {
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
                }
                (Err(memory), Err(stored)) => assert_eq!(stored, memory),
                _ => panic!("the memory and indexed readers disagree on whether the GIF reads"),
            }
        };
        same(&gif(4, 3, &[0, 1, 2, 3, 3, 2, 1, 0, 0, 0, 1, 1], true));
        let mut sent = Vec::new();
        for (first, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
            for row in (first..10).step_by(step) {
                sent.extend((0..1_031).map(|x| ((x + row) % 4) as u8));
            }
        }
        let mut interlaced = screen(1_032, 11);
        frame(&mut interlaced, [2, 1, 1_031, 10], &sent, 1, true);
        // A different second frame must never replace the first, even if it
        // is incomplete. The first frame also extends past the right edge.
        frame(&mut interlaced, [0, 0, 1, 1], &[2], 0, false);
        interlaced.pop();
        same(&interlaced);

        let mut local = screen(3, 2);
        local[10] = 0;
        local.truncate(13);
        frame(
            &mut local,
            [1, 0, 3, 3],
            &[0, 1, 2, 3, 0, 1, 2, 3, 1],
            1,
            true,
        );
        // Replace the absent global table with a frame-local table.
        local[13 + 17] |= 0x81;
        local.splice(
            13 + 18..13 + 18,
            [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
        );
        local.push(0x3b);
        same(&local);
        for cut in 0..local.len() {
            same(&local[..cut]);
        }

        let mut short = screen(4, 1);
        short.extend_from_slice(&[0x2c, 0, 0, 0, 0, 4, 0, 1, 0, 0, 2]);
        short.extend_from_slice(&[1, compress(&[1, 1, 1, 1], 2)[0], 0, 0x3b]);
        same(&short);
        // A bad minimum code size is source damage in either backend.
        short[35] = 0;
        same(&short);
    }
}
