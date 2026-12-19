//! RIFF WebP reader (VP8 lossy, VP8L lossless, VP8X ALPH/animation): animations decode only frame 1
//! onto a transparent canvas (ignoring background colour hint, matching libwebp), and ICC/Exif/XMP
//! chunks are skipped.
//! Header dimensions are checked against caller limits before pixel allocation; all other
//! allocations are bounded by size or format limits.

mod lossless;
mod lossy;

use super::{canvas, check, finished, memory, Limits, Picture, Unreadable};

// A first picture needs only a handful of chunks. Bound header traversal as
// well as retained bytes so tiny or empty chunks cannot occupy the UI thread.
const MAX_FIRST_PICTURE_CHUNKS: usize = 4096;

pub fn looks_like(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP"
}

/// Reads declared dimensions from the first chunk header alone (canvas for extended VP8X, image
/// otherwise) without decoding pixels.
pub fn size(bytes: &[u8]) -> Result<(u32, u32), Unreadable> {
    if !looks_like(bytes) {
        return Err(Unreadable::NotAPicture);
    }
    let name = bytes.get(12..16).ok_or(Unreadable::Truncated)?;
    let data = bytes.get(20..).unwrap_or_default();
    match name {
        b"VP8 " => lossy::size(data),
        b"VP8L" => lossless::size(data),
        b"VP8X" => Extended::read(data).map(|extended| (extended.width, extended.height)),
        _ => Err(damaged("its first chunk is not a picture")),
    }
}

pub fn decode(bytes: &[u8], limits: Limits) -> Result<Picture, Unreadable> {
    let mut chunks = Chunks::of(bytes)?;
    let first = chunks
        .next()
        .ok_or_else(|| damaged("it holds no picture"))??;
    match &first.name {
        b"VP8 " | b"VP8L" => {
            let (width, height) = stated_size(&first)?;
            check(width, height, limits)?;
            let pixels = image(&first, None, width, height)?;
            finished(width, height, pixels)
        }
        b"VP8X" => {
            let extended = Extended::read(first.data)?;
            check(extended.width, extended.height, limits)?;
            if extended.animated {
                first_frame(chunks, &extended)
            } else {
                still(chunks, &extended)
            }
        }
        _ => Err(damaged("its first chunk is not a picture")),
    }
}

/// Read the existing codecs into the operation's indexed raster. All codec
/// planes and transform images share the caller's scratch file and cache.
pub(crate) fn decode_indexed(
    bytes: &[u8],
    limits: Limits,
    scratch: &super::scratch::Scratch,
) -> Result<super::scratch::Raster, Unreadable> {
    let mut chunks = Chunks::of(bytes)?;
    let first = chunks
        .next()
        .ok_or_else(|| damaged("it holds no picture"))??;
    match &first.name {
        b"VP8 " | b"VP8L" => {
            let (width, height) = stated_size(&first)?;
            check(width, height, limits)?;
            let raster = super::scratch::Raster::new(width, height, 0, scratch)?;
            image_indexed(&first, None, width, height, &raster, 0, 0, scratch)?;
            Ok(raster)
        }
        b"VP8X" => {
            let extended = Extended::read(first.data)?;
            check(extended.width, extended.height, limits)?;
            let raster = super::scratch::Raster::new(extended.width, extended.height, 0, scratch)?;
            if extended.animated {
                for chunk in chunks {
                    let chunk = chunk?;
                    if &chunk.name != b"ANMF" {
                        continue;
                    }
                    let header = chunk.data.get(..16).ok_or(Unreadable::Truncated)?;
                    let field = |at: usize| {
                        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], 0])
                    };
                    let (left, top) = (2 * field(0), 2 * field(3));
                    let (width, height) = (field(6) + 1, field(9) + 1);
                    if u64::from(left) + u64::from(width) > u64::from(extended.width)
                        || u64::from(top) + u64::from(height) > u64::from(extended.height)
                    {
                        return Err(damaged("its first frame reaches past its canvas"));
                    }
                    if !frame_indexed(
                        Chunks::within(&chunk.data[16..]),
                        width,
                        height,
                        &raster,
                        left,
                        top,
                        scratch,
                    )? {
                        return Err(damaged("its first frame holds no picture"));
                    }
                    return Ok(raster);
                }
                Err(damaged("its animation holds no frames"))
            } else if frame_indexed(
                chunks,
                extended.width,
                extended.height,
                &raster,
                0,
                0,
                scratch,
            )? {
                Ok(raster)
            } else {
                Err(damaged("it holds no picture"))
            }
        }
        _ => Err(damaged("its first chunk is not a picture")),
    }
}

fn frame_indexed(
    chunks: Chunks<'_>,
    width: u32,
    height: u32,
    raster: &super::scratch::Raster,
    left: u32,
    top: u32,
    scratch: &super::scratch::Scratch,
) -> Result<bool, Unreadable> {
    let mut alpha = None;
    for chunk in chunks {
        let chunk = chunk?;
        match &chunk.name {
            b"ALPH" if alpha.is_none() => alpha = Some(chunk.data),
            b"VP8 " | b"VP8L" => {
                if stated_size(&chunk)? != (width, height) {
                    return Err(damaged(format!(
                        "its picture is not the {width} by {height} pixels its container states"
                    )));
                }
                image_indexed(&chunk, alpha, width, height, raster, left, top, scratch)?;
                return Ok(true);
            }
            _ => {}
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn image_indexed(
    chunk: &Chunk<'_>,
    alpha: Option<&[u8]>,
    width: u32,
    height: u32,
    raster: &super::scratch::Raster,
    left: u32,
    top: u32,
    scratch: &super::scratch::Scratch,
) -> Result<(), Unreadable> {
    if &chunk.name == b"VP8L" {
        let pixels = lossless::decode_indexed(chunk.data, width, height, scratch)?;
        let mut span = [0; 256];
        for y in 0..height {
            for x in (0..width).step_by(span.len()) {
                let count = span.len().min((width - x) as usize);
                pixels.read(y as usize * width as usize + x as usize, &mut span[..count])?;
                raster.write_span(top + y, left + x, &span[..count])?;
            }
        }
        return Ok(());
    }
    let decoded = lossy::decode_with(chunk.data, Some(scratch))?;
    let alpha = alpha
        .map(|data| alpha_plane_with(data, width, height, Some(scratch)))
        .transpose()?;
    decoded.write_indexed(raster, left, top, alpha.as_ref())
}

/// Streams only frame 1 without loading later frames or metadata; retains at most the first
/// relevant ALPH chunk (even if empty) and checks chunk lengths against the original RIFF
/// container.
/// Refuses retained data past `still_limit` before allocation/read; skipped chunks bypass the byte
/// budget but are capped at 4,096 chunks.
pub fn decode_reader(
    reader: &mut (impl std::io::Read + std::io::Seek),
    length: u64,
    limits: Limits,
    still_limit: u64,
) -> Result<Picture, Unreadable> {
    decode_reader_with(
        reader,
        length,
        limits,
        still_limit,
        Some(MAX_FIRST_PICTURE_CHUNKS),
    )
}

/// Read a user file's first frame; its validated container bounds traversal.
pub fn decode_user_reader(
    reader: &mut (impl std::io::Read + std::io::Seek),
    length: u64,
    limits: Limits,
) -> Result<Picture, Unreadable> {
    decode_reader_with(reader, length, limits, u64::MAX, None)
}

fn decode_reader_with(
    reader: &mut (impl std::io::Read + std::io::Seek),
    length: u64,
    limits: Limits,
    still_limit: u64,
    chunk_limit: Option<usize>,
) -> Result<Picture, Unreadable> {
    use std::io::SeekFrom;
    let mut header = [0; 12];
    reader.read_exact(&mut header).map_err(stream_error)?;
    if !looks_like(&header) {
        return Err(Unreadable::NotAPicture);
    }
    let end = u64::from(u32::from_le_bytes(
        header[4..8].try_into().expect("four bytes"),
    )) + 8;
    if end < 12 {
        return Err(damaged("its container says it holds nothing"));
    }
    if end > length {
        return Err(Unreadable::Truncated);
    }
    let mut compact = header.to_vec();
    let mut at = 12;
    let mut first = true;
    let mut animated = false;
    let mut retained_alpha = false;
    let mut walked = 0;
    loop {
        if at == end {
            break;
        }
        if end - at < 8 {
            return Err(Unreadable::Truncated);
        }
        if chunk_limit == Some(walked) {
            return Err(damaged("it has too many chunks before its first picture"));
        }
        walked += 1;
        let mut chunk = [0; 8];
        reader.read_exact(&mut chunk).map_err(stream_error)?;
        at += 8;
        let count = u32::from_le_bytes(chunk[4..].try_into().expect("four bytes"));
        let after = at + u64::from(count);
        if after > end {
            return Err(Unreadable::Truncated);
        }
        let name = &chunk[..4];
        if first && !matches!(name, b"VP8X" | b"VP8 " | b"VP8L") {
            return Err(damaged("its first chunk is not a picture"));
        }
        let extended = first && name == b"VP8X";
        let picture = if animated {
            name == b"ANMF"
        } else {
            matches!(name, b"VP8 " | b"VP8L")
        };
        let alpha = !animated && name == b"ALPH" && !retained_alpha;
        let keep = extended || picture || alpha;
        if alpha {
            retained_alpha = true;
        }
        if keep {
            // Only 10 bytes of VP8X are read even if a writer pads the chunk.
            let kept = if extended { count.min(10) } else { count };
            if u64::from(kept) > still_limit {
                return Err(Unreadable::TooManyBytes { limit: still_limit });
            }
            memory::reserve(
                &mut compact,
                9_usize
                    .checked_add(usize::try_from(kept).map_err(|_| Unreadable::OutOfMemory)?)
                    .ok_or(Unreadable::OutOfMemory)?,
                None,
            )?;
            compact.extend_from_slice(name);
            compact.extend_from_slice(&kept.to_le_bytes());
            let start = compact.len();
            compact.resize(start + kept as usize, 0);
            reader
                .read_exact(&mut compact[start..])
                .map_err(stream_error)?;
            if extended {
                let canvas = Extended::read(&compact[start..])?;
                check(canvas.width, canvas.height, limits)?;
                animated = canvas.animated;
            }
            if kept & 1 != 0 {
                compact.push(0);
            }
        }
        if picture {
            break;
        }
        at = (after + u64::from(count & 1)).min(end);
        reader.seek(SeekFrom::Start(at)).map_err(stream_error)?;
        first = false;
    }
    let stated = u32::try_from(compact.len() - 8).map_err(|_| Unreadable::OutOfMemory)?;
    compact[4..8].copy_from_slice(&stated.to_le_bytes());
    decode(&compact, limits)
}

fn stream_error(error: std::io::Error) -> Unreadable {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        Unreadable::Truncated
    } else {
        damaged(format!("it could not be read: {error}"))
    }
}

fn damaged(reason: impl Into<String>) -> Unreadable {
    Unreadable::Damaged(reason.into())
}

fn room<T>(count: usize) -> Result<Vec<T>, Unreadable> {
    let mut items = Vec::new();
    memory::reserve(&mut items, count, None)?;
    Ok(items)
}

fn filled<T: Clone>(count: usize, value: T) -> Result<Vec<T>, Unreadable> {
    let mut items = room(count)?;
    items.resize(count, value);
    Ok(items)
}

/// Storage shared by the ordinary and indexed codecs. The indexed variant
/// keeps every image-sized plane in the operation's existing scratch file.
enum Backing<T: super::scratch::Stored> {
    Memory(Vec<T>),
    Indexed(super::scratch::Array<T>),
}

impl<T: super::scratch::Stored> Backing<T> {
    fn new(
        count: usize,
        value: T,
        scratch: Option<&super::scratch::Scratch>,
    ) -> Result<Self, Unreadable> {
        match scratch {
            Some(scratch) => scratch.array(count, value).map(Self::Indexed),
            None => filled(count, value).map(Self::Memory),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Memory(values) => values.len(),
            Self::Indexed(values) => values.len(),
        }
    }

    fn get(&self, at: usize) -> Result<T, Unreadable> {
        match self {
            Self::Memory(values) => values
                .get(at)
                .copied()
                .ok_or_else(|| damaged("its WebP storage index is outside its plane")),
            Self::Indexed(values) => values.get(at),
        }
    }

    fn get_or(&self, at: usize, default: T) -> Result<T, Unreadable> {
        if at < self.len() {
            self.get(at)
        } else {
            Ok(default)
        }
    }

    fn set(&mut self, at: usize, value: T) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => {
                *values
                    .get_mut(at)
                    .ok_or_else(|| damaged("its WebP storage index is outside its plane"))? = value;
                Ok(())
            }
            Self::Indexed(values) => values.set(at, value),
        }
    }

    fn read(&self, start: usize, out: &mut [T]) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => {
                let end = start
                    .checked_add(out.len())
                    .ok_or(Unreadable::OutOfMemory)?;
                out.copy_from_slice(
                    values
                        .get(start..end)
                        .ok_or_else(|| damaged("its WebP storage span is outside its plane"))?,
                );
                Ok(())
            }
            Self::Indexed(values) => values.read(start, out),
        }
    }

    fn write(&mut self, start: usize, source: &[T]) -> Result<(), Unreadable> {
        match self {
            Self::Memory(values) => {
                let end = start
                    .checked_add(source.len())
                    .ok_or(Unreadable::OutOfMemory)?;
                values
                    .get_mut(start..end)
                    .ok_or_else(|| damaged("its WebP storage span is outside its plane"))?
                    .copy_from_slice(source);
                Ok(())
            }
            Self::Indexed(values) => values.write(start, source),
        }
    }

    fn into_memory(self) -> Result<Vec<T>, Unreadable> {
        match self {
            Self::Memory(values) => Ok(values),
            Self::Indexed(_) => Err(damaged(
                "its indexed WebP plane cannot be returned as a memory image",
            )),
        }
    }
}

struct Chunk<'a> {
    name: [u8; 4],
    data: &'a [u8],
}

struct Chunks<'a> {
    rest: &'a [u8],
}

impl<'a> Chunks<'a> {
    /// The chunks of a WebP file. The RIFF header states how long the file
    /// is; a file shorter than that was cut off, and anything after it is
    /// not part of the picture.
    fn of(bytes: &'a [u8]) -> Result<Self, Unreadable> {
        if !looks_like(bytes) {
            return Err(Unreadable::NotAPicture);
        }
        let stated = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        if stated < 4 {
            return Err(damaged("its container says it holds nothing"));
        }
        let end = stated.checked_add(8).ok_or(Unreadable::Truncated)?;
        let payload = bytes.get(12..end).ok_or(Unreadable::Truncated)?;
        Ok(Self { rest: payload })
    }

    /// The chunks inside a chunk, such as an animation frame's.
    const fn within(data: &'a [u8]) -> Self {
        Self { rest: data }
    }

    fn split(rest: &'a [u8]) -> Result<(Chunk<'a>, &'a [u8]), Unreadable> {
        let header = rest.get(..8).ok_or(Unreadable::Truncated)?;
        let name = [header[0], header[1], header[2], header[3]];
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let end = size.checked_add(8).ok_or(Unreadable::Truncated)?;
        let data = rest.get(8..end).ok_or(Unreadable::Truncated)?;
        // A chunk of odd size is followed by a byte of padding, which the
        // last chunk of a file sometimes goes without.
        let after = rest.get(end + (size & 1)..).unwrap_or_default();
        Ok((Chunk { name, data }, after))
    }
}

impl<'a> Iterator for Chunks<'a> {
    type Item = Result<Chunk<'a>, Unreadable>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        Some(match Self::split(self.rest) {
            Ok((chunk, after)) => {
                self.rest = after;
                Ok(chunk)
            }
            Err(refusal) => {
                self.rest = &[];
                Err(refusal)
            }
        })
    }
}

/// What an extended file's `VP8X` chunk says.
struct Extended {
    animated: bool,
    width: u32,
    height: u32,
}

impl Extended {
    fn read(data: &[u8]) -> Result<Self, Unreadable> {
        let header = data.get(..10).ok_or(Unreadable::Truncated)?;
        let edge =
            |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], 0]) + 1;
        Ok(Self {
            animated: header[0] & 0x02 != 0,
            width: edge(4),
            height: edge(7),
        })
    }
}

fn stated_size(chunk: &Chunk<'_>) -> Result<(u32, u32), Unreadable> {
    match &chunk.name {
        b"VP8L" => lossless::size(chunk.data),
        _ => lossy::size(chunk.data),
    }
}

/// An extended still: the picture chunk, and the alpha chunk before it if
/// there is one, on a canvas of exactly the picture's size.
fn still(chunks: Chunks<'_>, extended: &Extended) -> Result<Picture, Unreadable> {
    let pixels = frame(chunks, extended.width, extended.height)?
        .ok_or_else(|| damaged("it holds no picture"))?;
    finished(extended.width, extended.height, pixels)
}

/// The picture among `chunks`, which must be `width` by `height`, with
/// its alpha chunk if it is lossy and has one; nothing when there is no
/// picture.
fn frame(chunks: Chunks<'_>, width: u32, height: u32) -> Result<Option<Vec<u32>>, Unreadable> {
    let mut alpha = None;
    for chunk in chunks {
        let chunk = chunk?;
        match &chunk.name {
            b"ALPH" if alpha.is_none() => alpha = Some(chunk.data),
            b"VP8 " | b"VP8L" => {
                if stated_size(&chunk)? != (width, height) {
                    return Err(damaged(format!(
                        "its picture is not the {width} by {height} pixels its container states"
                    )));
                }
                return image(&chunk, alpha, width, height).map(Some);
            }
            _ => {}
        }
    }
    Ok(None)
}

/// One picture chunk's pixels, of a size already checked against the
/// limits and against the chunk's own header, once the memory its coding
/// holds is free.
fn image(
    chunk: &Chunk<'_>,
    alpha: Option<&[u8]>,
    width: u32,
    height: u32,
) -> Result<Vec<u32>, Unreadable> {
    // A lossless picture is asked about once the transforms in front of its
    // pixels say what it holds.
    if &chunk.name == b"VP8L" {
        return lossless::decode(chunk.data, width, height);
    }
    // The low bits of an alpha chunk's first byte name its compression.
    let compressed = |alpha: &[u8]| alpha.first().is_some_and(|header| header & 0x03 == 1);
    memory::admit(
        Some((width, height)),
        memory::webp_lossy(width, height, alpha.map(compressed)),
    )?;
    let decoded = lossy::decode(chunk.data)?;
    let mut pixels = canvas(width, height, 0)?;
    decoded.write_argb(&mut pixels)?;
    if let Some(alpha) = alpha {
        let alpha = alpha_plane(alpha, width, height)?;
        for (pixel, alpha) in pixels.iter_mut().zip(alpha) {
            *pixel = (*pixel & 0x00ff_ffff) | (u32::from(alpha) << 24);
        }
    }
    Ok(pixels)
}

/// Reads `ALPH` chunk (1-byte header + raw or VP8L-green-channel plane, optionally filtered).
/// Ignores the 2-bit pre-processing level-reduction hint, matching libwebp when dithering is off.
fn alpha_plane(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Unreadable> {
    alpha_plane_with(data, width, height, None)?.into_memory()
}

fn alpha_plane_with(
    data: &[u8],
    width: u32,
    height: u32,
    scratch: Option<&super::scratch::Scratch>,
) -> Result<Backing<u8>, Unreadable> {
    let (&header, stream) = data.split_first().ok_or(Unreadable::Truncated)?;
    let count = usize::try_from(u64::from(width) * u64::from(height))
        .map_err(|_| Unreadable::OutOfMemory)?;
    let mut plane = match header & 0x03 {
        0 => {
            let raw = stream.get(..count).ok_or(Unreadable::Truncated)?;
            let mut plane = Backing::new(count, 0, scratch)?;
            plane.write(0, raw)?;
            plane
        }
        1 => {
            let pixels = lossless::decode_stream_with(stream, width, height, scratch)?;
            let mut plane = Backing::new(count, 0, scratch)?;
            for at in 0..count {
                plane.set(at, (pixels.get(at)? >> 8) as u8)?;
            }
            plane
        }
        method => {
            return Err(damaged(format!(
                "its alpha channel names compression method {method}, which does not exist"
            )))
        }
    };
    unfilter(&mut plane, width as usize, (header >> 2) & 0x03)?;
    Ok(plane)
}

/// Undo the alpha filter in its original order using already restored
/// neighbours, including the top-row and left-column special cases.
fn unfilter(plane: &mut Backing<u8>, width: usize, filter: u8) -> Result<(), Unreadable> {
    if filter == 0 || width == 0 {
        return Ok(());
    }
    let mut left = 0_u8;
    for at in 0..width.min(plane.len()) {
        left = plane.get(at)?.wrapping_add(left);
        plane.set(at, left)?;
    }
    let mut start = width;
    while start + width <= plane.len() {
        let mut left = plane.get(start)?.wrapping_add(plane.get(start - width)?);
        plane.set(start, left)?;
        for x in 1..width {
            let above = plane.get(start - width + x)?;
            let prediction = match filter {
                1 => left,
                2 => above,
                _ => (i32::from(left) + i32::from(above)
                    - i32::from(plane.get(start - width + x - 1)?))
                .clamp(0, 255) as u8,
            };
            left = plane.get(start + x)?.wrapping_add(prediction);
            plane.set(start + x, left)?;
        }
        start += width;
    }
    Ok(())
}

fn first_frame(chunks: Chunks<'_>, extended: &Extended) -> Result<Picture, Unreadable> {
    for chunk in chunks {
        let chunk = chunk?;
        if &chunk.name != b"ANMF" {
            continue;
        }
        let header = chunk.data.get(..16).ok_or(Unreadable::Truncated)?;
        let field = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], 0]);
        let (left, top) = (2 * field(0), 2 * field(3));
        let (width, height) = (field(6) + 1, field(9) + 1);
        if u64::from(left) + u64::from(width) > u64::from(extended.width)
            || u64::from(top) + u64::from(height) > u64::from(extended.height)
        {
            return Err(damaged("its first frame reaches past its canvas"));
        }
        let pixels = frame(Chunks::within(&chunk.data[16..]), width, height)?
            .ok_or_else(|| damaged("its first frame holds no picture"))?;
        let mut composed = canvas(extended.width, extended.height, 0)?;
        let canvas_width = extended.width as usize;
        for (row, line) in pixels.chunks_exact(width as usize).enumerate() {
            let start = (top as usize + row) * canvas_width + left as usize;
            if let Some(target) = composed.get_mut(start..start + line.len()) {
                target.copy_from_slice(line);
            }
        }
        return finished(extended.width, extended.height, composed);
    }
    Err(damaged("its animation holds no frames"))
}

#[cfg(test)]
mod tests {
    use super::{decode, looks_like, size, Limits, Picture, Unreadable};

    pub(super) const ROOMY: Limits = Limits {
        max_edge: 4096,
        max_pixels: 4096 * 4096,
    };

    // Written and decoded for reference by `fixtures/webp.py`, which says
    // how each was drawn and encoded.
    pub(super) const LOSSY: &[u8] = include_bytes!("../../fixtures/webp-lossy.webp");
    pub(super) const LOSSY_ALPHA: &[u8] = include_bytes!("../../fixtures/webp-lossy-alpha.webp");
    pub(super) const LOSSY_SIMPLE: &[u8] = include_bytes!("../../fixtures/webp-lossy-simple.webp");
    pub(super) const LOSSLESS: &[u8] = include_bytes!("../../fixtures/webp-lossless.webp");
    pub(super) const PALETTE: &[u8] = include_bytes!("../../fixtures/webp-lossless-palette.webp");
    pub(super) const ANIMATED: &[u8] = include_bytes!("../../fixtures/webp-animated.webp");

    const EVERY_FIXTURE: [(&str, &[u8]); 6] = [
        ("lossy", LOSSY),
        ("lossy with alpha", LOSSY_ALPHA),
        ("lossy, simple filter", LOSSY_SIMPLE),
        ("lossless", LOSSLESS),
        ("lossless palette", PALETTE),
        ("animated", ANIMATED),
    ];

    fn indexed_agrees(file: &[u8]) {
        let memory = decode(file, ROOMY).expect("memory WebP");
        let scratch = crate::picture::scratch::Scratch::for_test();
        let indexed = super::decode_indexed(file, ROOMY, &scratch).expect("indexed WebP");
        assert_eq!(
            (indexed.width(), indexed.height()),
            (
                u32::try_from(memory.width()).unwrap(),
                u32::try_from(memory.height()).unwrap()
            )
        );
        for y in 0..indexed.height() {
            for x in 0..indexed.width() {
                assert_eq!(
                    indexed.pixel(x, y).expect("stored pixel"),
                    memory.pixel(x as i32, y as i32),
                    "({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn indexed_codecs_preserve_pixels_transforms_alpha_and_first_frame() {
        // Existing fixtures exercise predictor, cross-colour, subtract-green,
        // packed palette, colour cache, multiple code groups, both VP8 filters,
        // compressed alpha, and a first frame offset on a transparent canvas.
        for (_, file) in EVERY_FIXTURE {
            indexed_agrees(file);
        }
    }

    #[test]
    fn indexed_codecs_preserve_damaged_source_refusals() {
        for (_, file) in EVERY_FIXTURE {
            for cut in [13, file.len() / 2, file.len() - 1] {
                let scratch = crate::picture::scratch::Scratch::for_test();
                let expected = decode(&file[..cut], ROOMY).expect_err("cut container");
                let actual = super::decode_indexed(&file[..cut], ROOMY, &scratch)
                    .err()
                    .expect("cut indexed container");
                assert_eq!(actual, expected);
            }
            let length = picture_length(file);
            for keep in [0, length / 4, length / 2] {
                let cut = with_picture_cut(file, keep);
                let scratch = crate::picture::scratch::Scratch::for_test();
                let expected = decode(&cut, ROOMY).expect_err("cut codec");
                let actual = super::decode_indexed(&cut, ROOMY, &scratch)
                    .err()
                    .expect("cut indexed codec");
                assert_eq!(actual, expected);
            }
        }
    }

    /// A picture as Pillow decodes it through libwebp: its size, a hash of
    /// every pixel, and a few pixels to say where a mismatch is.
    pub(super) struct Reference {
        pub(super) width: i32,
        pub(super) height: i32,
        pub(super) hash: u64,
        pub(super) spots: &'static [(i32, i32, u32)],
    }

    /// FNV-1a, 64 bits, over every pixel's alpha, red, green and blue bytes
    /// in that order: the hash `fixtures/webp.py` prints.
    pub(super) fn fnv(picture: &Picture) -> u64 {
        picture
            .pixels()
            .iter()
            .flat_map(|pixel| pixel.to_be_bytes())
            .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    pub(super) fn matches(picture: &Picture, reference: &Reference) {
        assert_eq!(
            (picture.width(), picture.height()),
            (reference.width, reference.height)
        );
        for &(x, y, expected) in reference.spots {
            assert_eq!(
                picture.pixel(x, y),
                expected,
                "pixel ({x}, {y}): this decoder says {:08x}, libwebp {expected:08x}",
                picture.pixel(x, y)
            );
        }
        assert_eq!(fnv(picture), reference.hash, "some pixel differs");
    }

    /// 8x8 grid of average RGBA values for comparing lossy decodes against libwebp.
    /// Block averages avoid false failures from decoder-specific chroma interpolation/rounding
    /// while still catching mode, filter, probability, or colour-conversion bugs.
    pub(super) fn cells(picture: &Picture) -> [[u8; 4]; 64] {
        let mut grid = [[0_u8; 4]; 64];
        let (width, height) = (picture.width(), picture.height());
        for (at, cell) in grid.iter_mut().enumerate() {
            let (column, row) = (at as i32 % 8, at as i32 / 8);
            let mut sums = [0_u32; 4];
            let mut counted = 0;
            for y in row * height / 8..(row + 1) * height / 8 {
                for x in column * width / 8..(column + 1) * width / 8 {
                    let pixel = picture.pixel(x, y);
                    for (channel, sum) in sums.iter_mut().enumerate() {
                        *sum += (pixel >> [16, 8, 0, 24][channel]) & 0xff;
                    }
                    counted += 1;
                }
            }
            *cell = sums.map(|sum| (sum / counted) as u8);
        }
        grid
    }

    pub(super) fn agrees(picture: &Picture, reference: &[[u8; 4]; 64], tolerance: i32) {
        for (at, (mine, theirs)) in cells(picture).iter().zip(reference).enumerate() {
            for channel in 0..4 {
                let apart = i32::from(mine[channel]) - i32::from(theirs[channel]);
                assert!(
                    apart.abs() <= tolerance,
                    "cell {at} channel {channel}: this decoder says {mine:?}, libwebp {theirs:?}"
                );
            }
        }
    }

    pub(super) fn chunk_bytes(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = name.to_vec();
        bytes.extend_from_slice(
            &u32::try_from(data.len())
                .expect("a small chunk")
                .to_le_bytes(),
        );
        bytes.extend_from_slice(data);
        if data.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    }

    pub(super) fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let body: Vec<u8> = chunks
            .iter()
            .flat_map(|(name, data)| chunk_bytes(name, data))
            .collect();
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(
            &u32::try_from(body.len() + 4)
                .expect("a small file")
                .to_le_bytes(),
        );
        file.extend_from_slice(b"WEBP");
        file.extend_from_slice(&body);
        file
    }

    pub(super) fn chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        super::Chunks::of(file)
            .expect("a WebP file")
            .map(|chunk| {
                let chunk = chunk.expect("a whole chunk");
                (chunk.name, chunk.data.to_vec())
            })
            .collect()
    }

    pub(super) fn chunk(file: &[u8], name: &[u8; 4]) -> Vec<u8> {
        chunks(file)
            .into_iter()
            .find(|(found, _)| found == name)
            .map(|(_, data)| data)
            .expect("the chunk")
    }

    fn u24(value: u32) -> [u8; 3] {
        let [low, middle, high, _] = value.to_le_bytes();
        [low, middle, high]
    }

    fn canvas_header(flags: u8, width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![flags, 0, 0, 0];
        data.extend_from_slice(&u24(width - 1));
        data.extend_from_slice(&u24(height - 1));
        data
    }

    fn frame_data(
        left: u32,
        top: u32,
        width: u32,
        height: u32,
        chunks: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        let mut data = Vec::new();
        for field in [left / 2, top / 2, width - 1, height - 1, 100] {
            data.extend_from_slice(&u24(field));
        }
        data.push(0);
        for (name, chunk) in chunks {
            data.extend_from_slice(&chunk_bytes(name, chunk));
        }
        data
    }

    #[test]
    fn bytes_that_are_not_riff_webp_are_not_a_picture() {
        for bytes in [
            b"RIFF\x10\x00\x00\x00WAVEfmt ".as_slice(),
            b"RIFF",
            b"",
            b"not a picture at all",
        ] {
            assert!(!looks_like(bytes));
            assert_eq!(decode(bytes, ROOMY), Err(Unreadable::NotAPicture));
            assert_eq!(size(bytes), Err(Unreadable::NotAPicture));
        }
        for (name, file) in EVERY_FIXTURE {
            assert!(looks_like(file), "{name}");
        }
    }

    #[test]
    fn the_size_is_read_from_the_first_header_alone() {
        for (name, file, stated) in [
            ("lossy", LOSSY, (96, 64)),
            ("lossy with alpha", LOSSY_ALPHA, (90, 60)),
            ("lossy, simple filter", LOSSY_SIMPLE, (75, 85)),
            ("lossless", LOSSLESS, (128, 96)),
            ("lossless palette", PALETTE, (64, 48)),
            ("animated", ANIMATED, (64, 48)),
        ] {
            assert_eq!(size(file), Ok(stated), "{name}");
            // Thirty bytes of a download are enough to know its size.
            assert_eq!(size(&file[..30]), Ok(stated), "{name}, first thirty bytes");
            assert_eq!(size(&file[..22]), Err(Unreadable::Truncated), "{name}, cut");
        }
    }

    #[test]
    fn a_header_past_the_limits_is_refused_before_anything_is_allocated() {
        let small = Limits {
            max_edge: 1024,
            max_pixels: 1024 * 1024,
        };
        // Every file below is a header and nothing else, so a reader that
        // went on to read pixels would answer that the file was cut short;
        // only a refusal from the header answers with the size.
        let mut lossless = vec![0x2f];
        lossless.extend_from_slice(&(16_383_u32 | (16_383 << 14)).to_le_bytes());
        let lossless = riff(&[(b"VP8L", &lossless)]);
        assert_eq!(size(&lossless), Ok((16_384, 16_384)));
        assert_eq!(
            decode(&lossless, small),
            Err(Unreadable::TooLarge {
                width: 16_384,
                height: 16_384
            })
        );

        let mut lossy = vec![0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a];
        lossy.extend_from_slice(&16_383_u16.to_le_bytes());
        lossy.extend_from_slice(&2_000_u16.to_le_bytes());
        let lossy = riff(&[(b"VP8 ", &lossy)]);
        assert_eq!(
            decode(&lossy, small),
            Err(Unreadable::TooLarge {
                width: 16_383,
                height: 2_000
            })
        );

        let extended = riff(&[(b"VP8X", &canvas_header(0x10, 1 << 24, 3))]);
        assert_eq!(size(&extended), Ok((1 << 24, 3)));
        assert_eq!(
            decode(&extended, ROOMY),
            Err(Unreadable::TooLarge {
                width: 1 << 24,
                height: 3
            })
        );
    }

    /// `webp-lossy-alpha.webp`, 90 by 60, as Pillow/libwebp decodes it.
    const LOSSY_ALPHA_CELLS: [[u8; 4]; 64] = [
        [0, 0, 253, 0],
        [0, 0, 253, 0],
        [76, 28, 217, 208],
        [121, 38, 192, 255],
        [163, 59, 185, 255],
        [187, 76, 180, 255],
        [202, 39, 156, 255],
        [237, 47, 144, 255],
        [0, 30, 236, 0],
        [0, 30, 236, 0],
        [66, 41, 202, 208],
        [144, 96, 190, 255],
        [155, 78, 175, 255],
        [182, 68, 153, 255],
        [211, 97, 157, 255],
        [231, 89, 146, 255],
        [11, 73, 212, 218],
        [38, 73, 199, 211],
        [87, 90, 183, 238],
        [123, 98, 165, 255],
        [205, 172, 128, 255],
        [240, 203, 59, 255],
        [218, 126, 108, 255],
        [234, 108, 124, 255],
        [14, 109, 193, 255],
        [47, 109, 176, 161],
        [76, 109, 162, 149],
        [144, 146, 169, 255],
        [234, 203, 53, 255],
        [250, 220, 38, 255],
        [239, 193, 68, 255],
        [233, 137, 111, 255],
        [21, 83, 104, 255],
        [36, 91, 104, 152],
        [88, 151, 151, 141],
        [127, 155, 141, 255],
        [244, 217, 53, 255],
        [251, 221, 39, 255],
        [241, 203, 56, 255],
        [240, 166, 102, 255],
        [21, 96, 90, 255],
        [34, 97, 82, 230],
        [77, 173, 128, 224],
        [145, 190, 145, 255],
        [200, 205, 71, 255],
        [248, 220, 43, 255],
        [233, 215, 101, 255],
        [234, 187, 82, 255],
        [21, 111, 85, 186],
        [36, 116, 74, 195],
        [89, 207, 128, 204],
        [132, 211, 121, 213],
        [175, 217, 125, 222],
        [189, 214, 95, 231],
        [210, 210, 67, 240],
        [241, 217, 82, 250],
        [27, 128, 75, 13],
        [36, 132, 64, 45],
        [79, 238, 97, 76],
        [136, 239, 115, 109],
        [153, 237, 81, 142],
        [193, 239, 90, 174],
        [217, 241, 86, 205],
        [238, 239, 49, 238],
    ];

    #[test]
    fn a_lossy_picture_keeps_its_alpha_channel() {
        let picture = decode(LOSSY_ALPHA, ROOMY).expect("a lossy WebP with alpha");
        assert_eq!((picture.width(), picture.height()), (90, 60));
        agrees(&picture, &LOSSY_ALPHA_CELLS, 1);
        let alpha = |x: i32, y: i32| picture.pixel(x, y) >> 24;
        // The clear corner, the opaque middle, and the half-clear disc
        // and the ramp along the bottom that `fixtures/webp.py` drew.
        assert_eq!(alpha(3, 3), 0);
        assert_eq!(alpha(23, 15), 0);
        assert_eq!(alpha(60, 30), 255);
        assert_eq!(alpha(80, 5), 255);
        assert!(alpha(22, 30).abs_diff(128) <= 2, "{}", alpha(22, 30));
        assert!(
            alpha(45, 55).abs_diff(255 * 45 / 89) <= 2,
            "{}",
            alpha(45, 55)
        );
    }

    #[test]
    fn every_alpha_filter_reads_back_exactly() {
        let (width, height) = (90_usize, 60_usize);
        let plane: Vec<u8> = (0..width * height)
            .map(|at| ((at % width) * 7 + (at / width) * 13 + (at % 17) * (at / width % 5)) as u8)
            .collect();
        let value = |x: usize, y: usize| i32::from(plane[y * width + x]);
        let vp8 = chunk(LOSSY_ALPHA, b"VP8 ");
        for filter in 0..4_u8 {
            // Filtered as an encoder filters: each value less its
            // prediction from the values before it.
            let mut alph = vec![filter << 2];
            for y in 0..height {
                for x in 0..width {
                    let prediction = match (x, y, filter) {
                        (_, _, 0) | (0, 0, _) => 0,
                        (_, 0, _) => value(x - 1, 0),
                        (0, _, _) => value(0, y - 1),
                        (_, _, 1) => value(x - 1, y),
                        (_, _, 2) => value(x, y - 1),
                        _ => {
                            (value(x - 1, y) + value(x, y - 1) - value(x - 1, y - 1)).clamp(0, 255)
                        }
                    };
                    alph.push((value(x, y) - prediction) as u8);
                }
            }
            let file = riff(&[
                (b"VP8X", &canvas_header(0x10, 90, 60)),
                (b"ALPH", &alph),
                (b"VP8 ", &vp8),
            ]);
            let picture = decode(&file, ROOMY).expect("a lossy WebP with raw alpha");
            indexed_agrees(&file);
            for (at, pixel) in picture.pixels().iter().enumerate() {
                assert_eq!(
                    (pixel >> 24) as u8,
                    plane[at],
                    "filter {filter}, pixel {at}"
                );
            }
        }
        let file = riff(&[
            (b"VP8X", &canvas_header(0x10, 90, 60)),
            (b"ALPH", &[0x02, 0, 0, 0]),
            (b"VP8 ", &vp8),
        ]);
        assert!(matches!(decode(&file, ROOMY), Err(Unreadable::Damaged(_))));
        let short = riff(&[
            (b"VP8X", &canvas_header(0x10, 90, 60)),
            (b"ALPH", &[0x00, 1, 2, 3]),
            (b"VP8 ", &vp8),
        ]);
        assert_eq!(decode(&short, ROOMY), Err(Unreadable::Truncated));
    }

    /// `webp-animated.webp`'s first frame on its canvas, as Pillow/libwebp
    /// decodes it.
    const ANIMATED_REFERENCE: Reference = Reference {
        width: 64,
        height: 48,
        hash: 0xf183f2d96de51f49,
        spots: &[
            (0, 0, 0x00000000),
            (10, 8, 0xffffffff),
            (41, 31, 0xfffadc28),
            (42, 32, 0x00000000),
            (25, 20, 0x8028c85a),
        ],
    };

    #[test]
    fn an_animation_is_read_as_its_first_frame_at_its_offset() {
        let picture = decode(ANIMATED, ROOMY).expect("an animated WebP");
        matches(&picture, &ANIMATED_REFERENCE);
        // Around the frame, which covers 10 to 41 across and 8 to 31 down,
        // there is nothing: not the second frame, and not the opaque white
        // the animation names as its background.
        for (x, y) in [(0, 0), (9, 8), (10, 7), (42, 20), (20, 32), (63, 47)] {
            assert_eq!(picture.pixel(x, y), 0, "({x}, {y})");
        }
    }

    #[test]
    fn a_lossy_frame_with_alpha_sits_at_its_offset_on_a_larger_canvas() {
        let still = decode(LOSSY_ALPHA, ROOMY).expect("a lossy WebP with alpha");
        let (alph, vp8) = (chunk(LOSSY_ALPHA, b"ALPH"), chunk(LOSSY_ALPHA, b"VP8 "));
        let file = riff(&[
            (b"VP8X", &canvas_header(0x12, 100, 70)),
            (b"ANIM", &[0; 6]),
            (
                b"ANMF",
                &frame_data(4, 6, 90, 60, &[(b"ALPH", &alph), (b"VP8 ", &vp8)]),
            ),
        ]);
        let picture = decode(&file, ROOMY).expect("an animation of one lossy frame");
        indexed_agrees(&file);
        assert_eq!((picture.width(), picture.height()), (100, 70));
        for y in 0..70 {
            for x in 0..100 {
                let expected = if (4..94).contains(&x) && (6..66).contains(&y) {
                    still.pixel(x - 4, y - 6)
                } else {
                    0
                };
                assert_eq!(picture.pixel(x, y), expected, "({x}, {y})");
            }
        }
    }

    #[test]
    fn a_picture_that_disagrees_with_its_canvas_is_refused() {
        let vp8 = chunk(LOSSY_ALPHA, b"VP8 ");
        let wider = riff(&[(b"VP8X", &canvas_header(0x10, 91, 60)), (b"VP8 ", &vp8)]);
        assert!(matches!(decode(&wider, ROOMY), Err(Unreadable::Damaged(_))));
        let outside = riff(&[
            (b"VP8X", &canvas_header(0x12, 100, 70)),
            (b"ANMF", &frame_data(12, 6, 90, 60, &[(b"VP8 ", &vp8)])),
        ]);
        assert_eq!(
            decode(&outside, ROOMY),
            Err(Unreadable::Damaged(
                "its first frame reaches past its canvas".to_owned()
            ))
        );
        let empty = riff(&[(b"VP8X", &canvas_header(0x12, 100, 70)), (b"ANIM", &[0; 6])]);
        assert!(matches!(decode(&empty, ROOMY), Err(Unreadable::Damaged(_))));
        let foreign = riff(&[(b"ICCP", &[0; 8])]);
        assert!(matches!(
            decode(&foreign, ROOMY),
            Err(Unreadable::Damaged(_))
        ));
    }

    #[test]
    fn webp_is_read_through_the_picture_module() {
        assert_eq!(
            crate::picture::decode(LOSSLESS, ROOMY),
            decode(LOSSLESS, ROOMY)
        );
        assert_eq!(
            crate::picture::size(LOSSY),
            Ok((crate::picture::Format::WebP, 96, 64))
        );
    }

    #[test]
    fn a_cut_file_is_refused_as_cut_short() {
        for (name, file) in EVERY_FIXTURE {
            for cut in [file.len() - 1, file.len() - 9, file.len() / 2, 40, 21, 13] {
                assert_eq!(
                    decode(&file[..cut], ROOMY),
                    Err(Unreadable::Truncated),
                    "{name} cut to {cut} bytes"
                );
            }
        }
    }

    /// A fixture with its picture chunk — the one inside the first frame,
    /// for an animation — cut to `keep` bytes and every size around it
    /// rewritten to match, so the cut reaches the decoder itself.
    fn with_picture_cut(file: &[u8], keep: usize) -> Vec<u8> {
        let mut rebuilt = Vec::new();
        let mut cut_one = false;
        for (name, data) in chunks(file) {
            let data = match &name {
                b"VP8 " | b"VP8L" if !cut_one => {
                    cut_one = true;
                    data[..keep.min(data.len())].to_vec()
                }
                b"ANMF" if !cut_one => {
                    cut_one = true;
                    let mut frame = data[..16].to_vec();
                    let inner = super::Chunks::within(&data[16..])
                        .map(|chunk| chunk.expect("a whole chunk"));
                    for chunk in inner {
                        let kept = if &chunk.name == b"ALPH" {
                            chunk.data
                        } else {
                            &chunk.data[..keep.min(chunk.data.len())]
                        };
                        frame.extend_from_slice(&chunk_bytes(&chunk.name, kept));
                    }
                    frame
                }
                _ => data,
            };
            rebuilt.push((name, data));
        }
        let borrowed: Vec<(&[u8; 4], &[u8])> = rebuilt
            .iter()
            .map(|(name, data)| (name, data.as_slice()))
            .collect();
        riff(&borrowed)
    }

    fn picture_length(file: &[u8]) -> usize {
        for (name, data) in chunks(file) {
            match &name {
                b"VP8 " | b"VP8L" => return data.len(),
                b"ANMF" => {
                    return super::Chunks::within(&data[16..])
                        .map(|chunk| chunk.expect("a whole chunk"))
                        .find(|chunk| &chunk.name != b"ALPH")
                        .map(|chunk| chunk.data.len())
                        .expect("a picture in the frame")
                }
                _ => {}
            }
        }
        panic!("the file holds no picture");
    }

    #[test]
    fn a_cut_picture_inside_a_whole_container_is_refused_and_never_panics() {
        for (name, file) in EVERY_FIXTURE {
            let length = picture_length(file);
            for eighth in 0..8 {
                let keep = length * eighth / 8;
                assert!(
                    decode(&with_picture_cut(file, keep), ROOMY).is_err(),
                    "{name} with its picture cut to {keep} bytes"
                );
            }
            for keep in (0..length).step_by(5) {
                let _ = decode(&with_picture_cut(file, keep), ROOMY);
            }
        }
    }

    #[test]
    fn flipped_bytes_never_panic() {
        let limits = Limits {
            max_edge: 1024,
            max_pixels: 1 << 20,
        };
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for (_, file) in EVERY_FIXTURE {
            for _ in 0..300 {
                let mut copy = file.to_vec();
                for _ in 0..1 + next() % 3 {
                    let at = (next() % copy.len() as u64) as usize;
                    copy[at] ^= 1 + (next() % 255) as u8;
                }
                let _ = decode(&copy, limits);
                let _ = size(&copy);
            }
        }
    }
}
