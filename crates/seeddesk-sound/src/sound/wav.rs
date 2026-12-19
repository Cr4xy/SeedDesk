//! Decoder-free WAV reader/writer: reads 8u/16s/24s/32s PCM and 32f/64f float (any channels/rate)
//! as stereo frames, refusing compressed WAV (e.g. ADPCM/MP3) by name rather than decoding noise.
//! Writes 16-bit stereo PCM via [`super::pcm::sixteen`] at the caller's rate.

use super::pcm;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Arc;

/// The sound one WAV file holds: stereo frames, left and right between minus
/// one and one, at the rate the file states.
#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub rate: u32,
    pub frames: Vec<[f32; 2]>,
    /// Damage in the whole source, independent of the requested prefix.
    pub incomplete: Option<Incompleteness>,
}

/// Damage in the data extent. Counts describe complete frames before any
/// caller prefix budget; a partial final frame is never offered as a sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Incompleteness {
    pub declared_frames: u64,
    pub present_frames: u64,
    pub partial_final_frame: bool,
}

/// Typed refusal so a caller can convert unsupported encodings separately
/// from malformed containers and actual read/allocation failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnsupportedEncoding { tag: u16 },
    Malformed(String),
    Io(String),
    NoMemory,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedEncoding { tag } => write!(
                f,
                "this WAV holds compressed sound of kind {tag}, which this app does not read"
            ),
            Self::Malformed(words) | Self::Io(words) => f.write_str(words),
            Self::NoMemory => {
                f.write_str("this machine does not have enough memory to read the sound")
            }
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
fn malformed(words: &str) -> Error {
    Error::Malformed(words.to_owned())
}
fn short_structure() -> Error {
    malformed("this WAV stops in the middle of its own structure")
}

/// Validated sample data in a file. The range contains bytes actually present;
/// frame count arithmetic works in u64 without allocating or reading samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub format: Format,
    pub data: Range<u64>,
    pub incomplete: Option<Incompleteness>,
}
impl Layout {
    #[must_use]
    pub fn len(&self) -> u64 {
        (self.data.end - self.data.start) / self.format.stride() as u64
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Parses WAV headers without reading samples; `actual_len` is the measured file length (not RIFF's
/// declared size).
/// Requires non-data chunks to be wholly present, while truncated `data` keeps complete frames and
/// reports damage before any prefix/paging limit.
pub fn layout(reader: &mut (impl Read + Seek), actual_len: u64) -> Result<Layout, Error> {
    if actual_len < 12 {
        return Err(malformed("that is not a WAV sound file"));
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut header = [0; 12];
    reader.read_exact(&mut header)?;
    let extended = &header[..4] == b"RF64";
    if (!extended && &header[..4] != b"RIFF") || &header[8..] != b"WAVE" {
        return Err(malformed("that is not a WAV sound file"));
    }
    let mut format = None;
    let mut at = 12_u64;
    // EBU Tech 3306: RF64 replaces sentinel sizes with ds64's u64 values.
    // Its optional table is read as needed, rather than allocated by size.
    let mut extended_data = None;
    let mut sizes = 0..0;
    if extended {
        if actual_len < 20 {
            return Err(short_structure());
        }
        let mut chunk = [0; 8];
        reader.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..].try_into().expect("four")));
        let end = 20_u64
            .checked_add(length)
            .filter(|end| *end <= actual_len)
            .ok_or_else(short_structure)?;
        if &chunk[..4] != b"ds64" || length < 28 {
            return Err(short_structure());
        }
        let mut fields = [0; 28];
        reader.read_exact(&mut fields)?;
        extended_data = Some(u64::from_le_bytes(fields[8..16].try_into().expect("eight")));
        let count = u64::from(u32::from_le_bytes(fields[24..].try_into().expect("four")));
        let table_end = 48_u64
            .checked_add(count.checked_mul(12).ok_or_else(short_structure)?)
            .filter(|table_end| *table_end <= end)
            .ok_or_else(short_structure)?;
        sizes = 48..table_end;
        at = end.checked_add(length & 1).ok_or_else(short_structure)?;
    }
    while at < actual_len {
        let start = at
            .checked_add(8)
            .filter(|start| *start <= actual_len)
            .ok_or_else(short_structure)?;
        reader.seek(SeekFrom::Start(at))?;
        let mut chunk = [0; 8];
        reader.read_exact(&mut chunk)?;
        let stated = u32::from_le_bytes(chunk[4..].try_into().expect("four"));
        let length = if extended && stated == u32::MAX {
            if &chunk[..4] == b"data" {
                extended_data.ok_or_else(short_structure)?
            } else {
                if sizes.is_empty() {
                    return Err(short_structure());
                }
                reader.seek(SeekFrom::Start(sizes.start))?;
                let mut entry = [0; 12];
                reader.read_exact(&mut entry)?;
                if entry[..4] != chunk[..4] {
                    return Err(short_structure());
                }
                sizes.start += 12;
                // Resume at this chunk's payload for fmt parsing below.
                reader.seek(SeekFrom::Start(start))?;
                u64::from_le_bytes(entry[4..].try_into().expect("eight"))
            }
        } else {
            u64::from(stated)
        };
        let end = start.checked_add(length).ok_or_else(short_structure)?;
        if &chunk[..4] == b"data" {
            let format: Format = format
                .ok_or_else(|| malformed("this WAV has samples before it says what they are"))?;
            let present = length.min(actual_len - start);
            let stride = format.stride() as u64;
            let incomplete = (present < length || present % stride != 0 || length % stride != 0)
                .then_some(Incompleteness {
                    declared_frames: length / stride,
                    present_frames: present / stride,
                    partial_final_frame: present % stride != 0 || length % stride != 0,
                });
            return Ok(Layout {
                format,
                data: start..start + present,
                incomplete,
            });
        }
        if end > actual_len {
            return Err(short_structure());
        }
        if &chunk[..4] == b"fmt " {
            // Only the fixed fields and extensible sub-format are needed.
            // Still validate the entire declared extent before reading them.
            let mut fields = [0; 40];
            let count = usize::try_from(length.min(fields.len() as u64)).expect("small header");
            reader.read_exact(&mut fields[..count])?;
            format = Some(Format::parse(&fields[..count])?);
        }
        at = end.checked_add(length & 1).ok_or_else(short_structure)?;
    }
    Err(malformed("this WAV carries no sound"))
}

/// Decodes up to `most_frames` through the validated layout and converter, still reporting source
/// damage when `most_frames == 0`.
pub fn decode(bytes: &[u8], most_frames: usize) -> Result<Recording, String> {
    decode_typed(bytes, most_frames).map_err(|error| error.to_string())
}
pub fn decode_typed(bytes: &[u8], most_frames: usize) -> Result<Recording, Error> {
    let layout = layout(&mut std::io::Cursor::new(bytes), bytes.len() as u64)?;
    let data = &bytes[layout.data.start as usize..layout.data.end as usize];
    recording(
        layout.format,
        data.chunks_exact(layout.format.stride())
            .map(|frame| layout.format.frame(frame)),
        data.len() / layout.format.stride(),
        most_frames,
        layout.incomplete,
    )
}
fn recording(
    format: Format,
    samples: impl Iterator<Item = [f32; 2]>,
    frames: usize,
    most_frames: usize,
    incomplete: Option<Incompleteness>,
) -> Result<Recording, Error> {
    let count = frames.min(most_frames);
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(count)
        .map_err(|_| Error::NoMemory)?;
    frames.extend(samples.take(count));
    Ok(Recording {
        rate: format.rate(),
        frames,
        incomplete,
    })
}

/// Every complete source frame at its own rate. Clones share the retained
/// allocation. Compact frames keep owned sample bytes; wider frames are decoded
/// once into the smaller stereo representation on the importing worker.
#[derive(Clone, Debug)]
pub struct Complete {
    rate: u32,
    storage: Storage,
    incomplete: Option<Incompleteness>,
}
#[derive(Clone, Debug)]
enum Storage {
    Bytes {
        samples: Arc<Vec<u8>>,
        format: Format,
    },
    Frames(Arc<Vec<[f32; 2]>>),
}
impl Complete {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        let layout = layout(&mut std::io::Cursor::new(&bytes), bytes.len() as u64)?;
        Self::from_samples(
            bytes,
            layout.data.start as usize..layout.data.end as usize,
            layout.format,
            layout.incomplete,
        )
    }
    pub(super) fn from_samples(
        mut bytes: Vec<u8>,
        range: Range<usize>,
        format: Format,
        incomplete: Option<Incompleteness>,
    ) -> Result<Self, Error> {
        let stride = format.stride();
        let count = range.len() / stride;
        let storage = if stride <= 8 {
            let end = range.start + count * stride;
            bytes.copy_within(range.start..end, 0);
            bytes.truncate(count * stride);
            Storage::Bytes {
                samples: Arc::new(bytes),
                format,
            }
        } else {
            let mut frames = Vec::new();
            frames
                .try_reserve_exact(count)
                .map_err(|_| Error::NoMemory)?;
            frames.extend(
                bytes[range]
                    .chunks_exact(stride)
                    .map(|frame| format.frame(frame)),
            );
            Storage::Frames(Arc::new(frames))
        };
        Ok(Self {
            rate: format.rate(),
            storage,
            incomplete,
        })
    }
    #[must_use]
    pub const fn rate(&self) -> u32 {
        self.rate
    }
    #[must_use]
    pub const fn incomplete(&self) -> Option<Incompleteness> {
        self.incomplete
    }
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.storage {
            Storage::Bytes { samples, format } => samples.len() / format.stride(),
            Storage::Frames(frames) => frames.len(),
        }
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Actual retained sample allocation, including spare imported Vec capacity.
    #[must_use]
    pub fn bytes(&self) -> usize {
        match &self.storage {
            Storage::Bytes { samples, .. } => samples.capacity(),
            Storage::Frames(frames) => frames.capacity() * std::mem::size_of::<[f32; 2]>(),
        }
    }
    /// Silence outside the recording; checked arithmetic never wraps an index.
    #[must_use]
    pub fn frame(&self, index: usize) -> [f32; 2] {
        match &self.storage {
            Storage::Bytes { samples, format } => index
                .checked_mul(format.stride())
                .and_then(|at| {
                    at.checked_add(format.stride())
                        .and_then(|end| samples.get(at..end))
                })
                .map_or([0.0; 2], |frame| format.frame(frame)),
            Storage::Frames(frames) => frames.get(index).copied().unwrap_or([0.0; 2]),
        }
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = [f32; 2]> + '_ {
        (0..self.len()).map(|index| self.frame(index))
    }
    pub fn prefix(&self, most_frames: usize) -> Result<Recording, Error> {
        let format = Format::pcm16(2, self.rate)?;
        recording(
            format,
            self.iter(),
            self.len(),
            most_frames,
            self.incomplete,
        )
    }
}
/// Sample equality ignores irrelevant container headers and storage choice.
impl PartialEq for Complete {
    fn eq(&self, other: &Self) -> bool {
        self.rate == other.rate && self.len() == other.len() && self.iter().eq(other.iter())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    channels: usize,
    rate: u32,
    bits: u16,
    floating: bool,
}

impl Format {
    fn parse(chunk: &[u8]) -> Result<Self, Error> {
        if chunk.len() < 16 {
            return Err(malformed("this WAV's format chunk stops short"));
        }
        let mut tag = u16::from_le_bytes([chunk[0], chunk[1]]);
        let channels = usize::from(u16::from_le_bytes([chunk[2], chunk[3]]));
        let rate = u32::from_le_bytes(chunk[4..8].try_into().expect("four"));
        let bits = u16::from_le_bytes([chunk[14], chunk[15]]);
        // The extensible form states its real kind in a sub-format at the end
        // of the chunk; its first two bytes are the tag every other file puts
        // at the front.
        if tag == 0xfffe {
            if chunk.len() < 26 {
                return Err(malformed("this WAV's extended format chunk stops short"));
            }
            tag = u16::from_le_bytes([chunk[24], chunk[25]]);
        }
        let floating = match tag {
            1 => false,
            3 => true,
            tag => return Err(Error::UnsupportedEncoding { tag }),
        };
        if channels == 0 || channels > 16 {
            return Err(Error::Malformed(format!(
                "this WAV names {channels} channels"
            )));
        }
        if rate == 0 || rate > 768_000 {
            return Err(Error::Malformed(format!("this WAV names a rate of {rate}")));
        }
        match (floating, bits) {
            (false, 8 | 16 | 24 | 32) | (true, 32 | 64) => {}
            _ => {
                return Err(Error::Malformed(format!(
                    "this WAV holds {bits}-bit samples, which this app does not read"
                )))
            }
        }
        Ok(Self {
            channels,
            rate,
            bits,
            floating,
        })
    }

    #[must_use]
    pub const fn rate(&self) -> u32 {
        self.rate
    }
    #[must_use]
    pub const fn stride(&self) -> usize {
        self.channels * (self.bits as usize / 8)
    }
    /// Convert a validated source frame; a short supplied slice is silence.
    #[must_use]
    pub fn frame(&self, bytes: &[u8]) -> [f32; 2] {
        if bytes.len() < self.stride() {
            return [0.0; 2];
        }
        let width = usize::from(self.bits / 8);
        let first = self.one(&bytes[..width]);
        if self.channels == 1 {
            [first, first]
        } else {
            [first, self.one(&bytes[width..2 * width])]
        }
    }
    pub fn pcm16(channels: usize, rate: u32) -> Result<Self, Error> {
        if rate == 0 {
            return Err(malformed("the sound's sample rate is zero"));
        }
        Ok(Self {
            channels: channels.clamp(1, 16),
            rate,
            bits: 16,
            floating: false,
        })
    }

    fn one(&self, bytes: &[u8]) -> f32 {
        match (self.floating, self.bits) {
            // Eight-bit samples are the one unsigned form, centred on 128.
            (false, 8) => (f32::from(bytes[0]) - 128.0) / 128.0,
            (false, 16) => pcm::from_sixteen(i16::from_le_bytes([bytes[0], bytes[1]])),
            (false, 24) => {
                let value = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8;
                value as f32 / 8_388_608.0
            }
            (false, 32) => {
                i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32
                    / 2_147_483_648.0
            }
            (true, 32) => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            (true, 64) => f64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]) as f32,
            _ => 0.0,
        }
    }
}

/// A sixteen-bit stereo WAV written a chunk at a time. The length is promised
/// before the header is written, and finish refuses a shorter or longer mix.
pub struct Writer<W: std::io::Write> {
    sink: W,
    expected: u64,
    written: u64,
}

impl<W: std::io::Write> Writer<W> {
    /// Refuse lengths that RIFF's real 32-bit size cannot represent.
    pub fn validate(rate: u32, frames: u64) -> Result<u32, String> {
        if rate == 0 || rate.checked_mul(4).is_none() {
            return Err("that sample rate cannot be written in a WAV file".to_owned());
        }
        frames.checked_mul(4).and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|bytes| bytes.checked_add(36).is_some())
            .ok_or_else(|| "that sound is longer than one WAV file's 4 GiB format limit; export it as a movie instead".to_owned())
    }

    /// Write the header once; keep the sink uncommitted until finish succeeds.
    pub fn new(mut sink: W, rate: u32, frames: u64) -> Result<Self, String> {
        let data_bytes = Self::validate(rate, frames)?;
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&2u16.to_le_bytes());
        header.extend_from_slice(&rate.to_le_bytes());
        header.extend_from_slice(&(rate * 4).to_le_bytes());
        header.extend_from_slice(&4u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data_bytes.to_le_bytes());
        sink.write_all(&header).map_err(|error| error.to_string())?;
        Ok(Self {
            sink,
            expected: frames,
            written: 0,
        })
    }

    /// Write this chunk, refusing an overrun before any of it reaches the sink.
    pub fn write_frames(&mut self, frames: &[[f32; 2]]) -> Result<(), String> {
        let after = self
            .written
            .checked_add(frames.len() as u64)
            .filter(|after| *after <= self.expected)
            .ok_or_else(|| "the sound mix produced more frames than promised".to_owned())?;
        // One PCM implementation also serves encode. A small caller chunk is
        // all the conversion holds; the whole recording is never interleaved.
        self.sink
            .write_all(&pcm::interleaved(frames))
            .map_err(|error| error.to_string())?;
        self.written = after;
        Ok(())
    }

    /// Check the final length and return the sink for its atomic commit.
    pub fn finish(mut self) -> Result<W, String> {
        if self.written != self.expected {
            return Err("the sound mix ended before all promised frames were written".to_owned());
        }
        self.sink.flush().map_err(|error| error.to_string())?;
        Ok(self.sink)
    }
}

pub fn encode(rate: u32, frames: &[[f32; 2]]) -> Result<Vec<u8>, String> {
    let mut writer = Writer::new(Vec::new(), rate, frames.len() as u64)?;
    for chunk in frames.chunks(48_000) {
        writer.write_frames(chunk)?;
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::{decode, encode, Recording};

    const RATE: u32 = 48_000;

    #[test]
    fn a_short_rf64_header_reports_a_truncated_structure_in_plain_words() {
        for length in 12..20 {
            let mut bytes = b"RF64\xff\xff\xff\xffWAVE".to_vec();
            bytes.resize(length, 0);
            let error =
                super::layout(&mut std::io::Cursor::new(&bytes), length as u64).unwrap_err();
            assert_eq!(
                error.to_string(),
                "this WAV stops in the middle of its own structure"
            );
        }
    }

    #[test]
    fn streaming_matches_encode_and_refuses_overrun_underrun_and_format_overflow() {
        let frames = tone();
        let mut streamed = super::Writer::new(Vec::new(), RATE, frames.len() as u64).unwrap();
        for chunk in frames.chunks(137) {
            streamed.write_frames(chunk).unwrap();
        }
        assert_eq!(streamed.finish().unwrap(), encode(RATE, &frames).unwrap());
        let mut writer = super::Writer::new(Vec::new(), RATE, 1).unwrap();
        assert!(writer.write_frames(&[[0.0; 2]; 2]).is_err());
        assert_eq!(writer.written, 0);
        assert!(writer.finish().is_err());
        assert!(super::Writer::<Vec<u8>>::validate(RATE, u64::MAX).is_err());
        let most = u64::from(u32::MAX - 36) / 4;
        assert!(super::Writer::<Vec<u8>>::validate(RATE, most).is_ok());
        assert!(super::Writer::<Vec<u8>>::validate(RATE, most + 1).is_err());
    }

    #[test]
    fn a_counting_sink_receives_one_header_and_the_exact_pcm_length() {
        #[derive(Default)]
        struct Count(u64);
        impl std::io::Write for Count {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 += bytes.len() as u64;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = super::Writer::new(Count::default(), RATE, 48_003).unwrap();
        writer.write_frames(&vec![[0.0; 2]; 48_000]).unwrap();
        writer.write_frames(&[[0.0; 2]; 3]).unwrap();
        assert_eq!(writer.finish().unwrap().0, 44 + 48_003 * 4);
    }

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut file = Vec::from(*b"RIFF");
        file.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&16u32.to_le_bytes());
        file.extend_from_slice(&tag.to_le_bytes());
        file.extend_from_slice(&channels.to_le_bytes());
        file.extend_from_slice(&rate.to_le_bytes());
        file.extend_from_slice(&(rate * u32::from(channels) * u32::from(bits / 8)).to_le_bytes());
        file.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        file.extend_from_slice(&bits.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(data);
        file
    }

    fn tone() -> Vec<[f32; 2]> {
        (0..12_000)
            .map(|index| {
                let phase = f64::from(index) * 220.0 / f64::from(RATE) * std::f64::consts::TAU;
                let value = (phase.sin() * 0.7) as f32;
                [value, value * 0.5]
            })
            .collect()
    }

    #[test]
    fn damaged_data_keeps_whole_frames_and_reports_damage_before_any_prefix_budget() {
        for present in [4, 6] {
            let mut file = wav(1, 2, RATE, 16, &[0; 8]);
            file.truncate(44 + present);
            for budget in [0, 1, 10] {
                let read = decode(&file, budget).unwrap();
                assert_eq!(read.frames.len(), budget.min(1));
                assert_eq!(
                    read.incomplete,
                    Some(super::Incompleteness {
                        declared_frames: 2,
                        present_frames: 1,
                        partial_final_frame: present == 6,
                    })
                );
            }
            let complete = super::Complete::from_bytes(file).unwrap();
            assert_eq!(complete.len(), 1);
            assert!(complete.incomplete().is_some());
        }
        let file = wav(1, 2, RATE, 16, &[0; 6]);
        let read = decode(&file, 0).unwrap();
        assert_eq!(
            read.incomplete,
            Some(super::Incompleteness {
                declared_frames: 1,
                present_frames: 1,
                partial_final_frame: true,
            })
        );
    }
    #[test]
    fn non_data_extents_are_strict_but_odd_mono_payload_padding_is_not_sound() {
        let mut oversized_format = wav(1, 2, RATE, 16, &[0; 8]);
        oversized_format[16..20].copy_from_slice(&1000_u32.to_le_bytes());
        assert!(matches!(
            super::decode_typed(&oversized_format, 0),
            Err(super::Error::Malformed(_))
        ));
        let mut unknown = Vec::from(*b"RIFF____WAVEJUNK");
        unknown.extend_from_slice(&1000_u32.to_le_bytes());
        unknown.extend_from_slice(&[0; 20]);
        assert!(super::decode_typed(&unknown, 0).is_err());
        let mut mono = wav(1, 1, RATE, 8, &[128, 192, 64]);
        mono.push(0);
        let read = decode(&mono, usize::MAX).unwrap();
        assert_eq!(read.frames, [[0.0; 2], [0.5; 2], [-0.5; 2]]);
        assert_eq!(read.incomplete, None);
    }
    #[test]
    fn complete_views_share_compact_bytes_and_decode_wider_frames_once() {
        let mut compact = wav(1, 2, RATE, 16, &[0, 64, 0, 192, 0, 32, 0, 224]);
        compact.shrink_to_fit();
        let allocation = compact.as_ptr();
        let capacity = compact.capacity();
        let owned = super::Complete::from_bytes(compact).unwrap();
        let clone = owned.clone();
        assert_eq!(owned.len(), 2);
        assert_eq!(owned.frame(1), [0.25, -0.25]);
        assert_eq!(owned.frame(usize::MAX), [0.0; 2]);
        assert_eq!(owned.bytes(), capacity);
        match (&owned.storage, &clone.storage) {
            (
                super::Storage::Bytes { samples: a, .. },
                super::Storage::Bytes { samples: b, .. },
            ) => {
                assert_eq!(a.as_ptr(), allocation);
                assert!(std::sync::Arc::ptr_eq(a, b));
            }
            _ => panic!("sixteen-bit stereo stays compact"),
        }
        let data: Vec<_> = [0.5_f64, -0.5, 0.25, -0.25]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let wide = super::Complete::from_bytes(wav(3, 2, RATE, 64, &data)).unwrap();
        assert_eq!(wide.bytes(), 16);
        assert_eq!(wide.frame(1), [0.25, -0.25]);
        assert!(matches!(wide.storage, super::Storage::Frames(_)));
        assert_eq!(wide.prefix(1).unwrap().frames, [[0.5, -0.5]]);
    }
    #[test]
    fn layouts_count_beyond_the_old_app_cap_without_allocating_sample_memory() {
        let count = 201_600_001_u64;
        let mut header = wav(1, 2, RATE, 16, &[]);
        header[40..44].copy_from_slice(&((count * 4) as u32).to_le_bytes());
        // This scripted file provides headers only; layout never reads sample
        // bytes, and its supplied measured extent represents the large file.
        let layout = super::layout(&mut std::io::Cursor::new(header), 44 + count * 4).unwrap();
        assert_eq!(layout.len(), count);
        assert_eq!(layout.incomplete, None);
        assert_eq!(layout.format.stride(), 4);
        assert_eq!(layout.format.rate(), RATE);
        assert_eq!(
            super::recording(
                layout.format,
                std::iter::empty(),
                usize::MAX,
                usize::MAX,
                None
            ),
            Err(super::Error::NoMemory)
        );
    }
    #[test]
    fn unsupported_encoding_is_typed_while_the_string_prefix_api_stays_compatible() {
        let file = wav(0x11, 1, RATE, 4, &[0; 8]);
        assert_eq!(
            super::decode_typed(&file, 0),
            Err(super::Error::UnsupportedEncoding { tag: 0x11 })
        );
        assert!(decode(&file, 0).unwrap_err().contains("compressed"));
    }

    #[test]
    fn a_sound_written_and_read_again_is_the_same_sound() {
        let frames = tone();
        let file = encode(RATE, &frames).expect("it encodes");
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(&file[8..12], b"WAVE");
        assert_eq!(file.len(), 44 + frames.len() * 4);
        let read = decode(&file, usize::MAX).expect("it reads back");
        assert_eq!(read.rate, RATE);
        assert_eq!(read.frames.len(), frames.len());
        for (index, (written, read)) in frames.iter().zip(&read.frames).enumerate() {
            for side in 0..2 {
                let difference = (written[side] - read[side]).abs();
                assert!(
                    difference < 0.001,
                    "frame {index} side {side} came back {difference} away"
                );
            }
        }
    }

    #[test]
    fn a_file_is_written_at_the_rate_it_is_given_and_read_at_its_own() {
        let file = encode(8_000, &[[0.0, 0.0]; 100]).expect("it encodes");
        let read = decode(&file, usize::MAX).expect("it reads");
        assert_eq!(read.rate, 8_000);
        assert_eq!(read.frames.len(), 100);
        let samples: Vec<u8> = (0..1_000i16)
            .flat_map(|index| ((index * 30) % 20_000).to_le_bytes())
            .collect();
        let read = decode(&wav(1, 1, 22_050, 16, &samples), usize::MAX).expect("it reads");
        assert_eq!(read.rate, 22_050, "the file's rate, unconverted");
        assert_eq!(read.frames.len(), 1_000);
    }

    #[test]
    fn every_depth_a_recorder_writes_is_read_the_same_way() {
        // Half of full scale, written six ways.
        let eight = wav(1, 1, RATE, 8, &[192, 192]);
        let sixteen = wav(1, 1, RATE, 16, &16_384i16.to_le_bytes().repeat(2));
        let twenty_four = wav(1, 1, RATE, 24, &[0x00, 0x00, 0x40, 0x00, 0x00, 0x40]);
        let thirty_two = wav(1, 1, RATE, 32, &1_073_741_824i32.to_le_bytes().repeat(2));
        let single = wav(3, 1, RATE, 32, &0.5f32.to_le_bytes().repeat(2));
        let double = wav(3, 1, RATE, 64, &0.5f64.to_le_bytes().repeat(2));
        for (name, file) in [
            ("eight", eight),
            ("sixteen", sixteen),
            ("twenty-four", twenty_four),
            ("thirty-two", thirty_two),
            ("float", single),
            ("double", double),
        ] {
            let read = decode(&file, usize::MAX).unwrap_or_else(|error| panic!("{name}: {error}"));
            let complete = super::Complete::from_bytes(file).unwrap();
            assert_eq!(complete.rate(), RATE);
            assert_eq!(complete.len(), 2);
            assert_eq!(complete.iter().collect::<Vec<_>>(), read.frames);
            let value = read.frames[0][0];
            assert!((value - 0.5).abs() < 0.01, "{name} came out at {value}");
            assert_eq!(
                read.frames[0][0], read.frames[0][1],
                "{name}: mono is heard from both sides"
            );
        }
    }

    #[test]
    fn stereo_stays_stereo_and_the_sides_do_not_swap() {
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&16_384i16.to_le_bytes());
            data.extend_from_slice(&(-16_384i16).to_le_bytes());
        }
        let read = decode(&wav(1, 2, RATE, 16, &data), usize::MAX).expect("it reads");
        assert!(read.frames[0][0] > 0.4);
        assert!(read.frames[0][1] < -0.4);
    }

    #[test]
    fn a_long_file_is_read_no_further_than_its_caller_allows() {
        let file = wav(1, 2, RATE, 16, &[0; 4 * 1_000]);
        let read = decode(&file, 250).expect("it reads");
        assert_eq!(
            read,
            Recording {
                rate: RATE,
                frames: vec![[0.0, 0.0]; 250],
                incomplete: None,
            }
        );
    }

    #[test]
    fn what_is_not_a_sound_file_is_refused_rather_than_guessed_at() {
        assert!(decode(&[], usize::MAX).is_err());
        assert!(decode(b"RIFF____AVI LIST", usize::MAX).is_err());
        let error =
            decode(&wav(0x0011, 1, RATE, 4, &[0; 8]), usize::MAX).expect_err("ADPCM is refused");
        assert!(error.contains("compressed"), "{error}");
        let mut headerless = Vec::from(*b"RIFF");
        headerless.extend_from_slice(&12u32.to_le_bytes());
        headerless.extend_from_slice(b"WAVEdata");
        headerless.extend_from_slice(&4u32.to_le_bytes());
        headerless.extend_from_slice(&[0, 0, 0, 0]);
        assert!(decode(&headerless, usize::MAX).is_err());
        // A chunk that says it is longer than anything is not followed into
        // nowhere.
        let mut endless = Vec::from(*b"RIFF");
        endless.extend_from_slice(&12u32.to_le_bytes());
        endless.extend_from_slice(b"WAVEJUNK");
        endless.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&endless, usize::MAX).is_err());
    }

    #[test]
    fn the_extensible_header_is_read_as_what_it_really_holds() {
        let mut file = Vec::from(*b"RIFF");
        let data = 8_192i16.to_le_bytes().repeat(2);
        file.extend_from_slice(&(60 + data.len() as u32).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&40u32.to_le_bytes());
        file.extend_from_slice(&0xfffeu16.to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&RATE.to_le_bytes());
        file.extend_from_slice(&(RATE * 2).to_le_bytes());
        file.extend_from_slice(&2u16.to_le_bytes());
        file.extend_from_slice(&16u16.to_le_bytes());
        // The extension: its size, the valid bits, the channel mask, and the
        // sub-format whose first two bytes say this is plain PCM.
        file.extend_from_slice(&22u16.to_le_bytes());
        file.extend_from_slice(&16u16.to_le_bytes());
        file.extend_from_slice(&3u32.to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&[0; 14]);
        file.extend_from_slice(b"data");
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&data);
        let read = decode(&file, usize::MAX).expect("an extensible header reads");
        assert!((read.frames[0][0] - 0.25).abs() < 0.01);
    }
    fn rf64(declared: u64, samples: &[u8]) -> Vec<u8> {
        let mut bytes = b"RF64".to_vec();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(b"WAVEds64");
        bytes.extend_from_slice(&28_u32.to_le_bytes());
        bytes.extend_from_slice(&(declared + 72).to_le_bytes());
        bytes.extend_from_slice(&declared.to_le_bytes());
        bytes.extend_from_slice(&(declared / 4).to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        let ordinary = encode(48_000, &[[0.25, -0.25]]).unwrap();
        bytes.extend_from_slice(&ordinary[12..36]);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(samples);
        bytes
    }

    #[test]
    fn rf64_uses_the_full_extent_and_preserves_short_data() {
        let declared = 5_u64 * 1024 * 1024 * 1024;
        let bytes = rf64(declared, &[]);
        assert_eq!(bytes.len(), 80);
        let parsed = super::layout(&mut std::io::Cursor::new(&bytes), 80 + declared).unwrap();
        assert_eq!(parsed.data, 80..80 + declared);
        assert_eq!(parsed.len(), declared / 4);
        assert_eq!(parsed.incomplete, None);
        let mut short = rf64(declared, &[0, 32, 0, 224, 1, 2]);
        let prefix = decode(&short, 1).unwrap();
        assert_eq!(prefix.frames, vec![[0.25, -0.25]]);
        assert_eq!(
            prefix.incomplete,
            Some(super::Incompleteness {
                declared_frames: declared / 4,
                present_frames: 1,
                partial_final_frame: true,
            })
        );
        let complete = super::Complete::from_bytes(short.clone()).unwrap();
        assert_eq!(complete.len(), 1);
        assert_eq!(complete.incomplete(), prefix.incomplete);
        short[16..20].copy_from_slice(&27_u32.to_le_bytes());
        assert!(decode(&short, 1).is_err());
        let mut broken = rf64(declared, &[]);
        broken[44..48].copy_from_slice(&1_u32.to_le_bytes());
        assert!(decode(&broken, 0).is_err());
        let mut overflow = rf64(0, &[]);
        overflow[28..36].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode(&overflow, 0).is_err());
    }

    #[test]
    fn rf64_accepts_normal_chunk_sizes_and_rejects_missing_ds64() {
        let mut bytes = rf64(4, &[0, 32, 0, 224]);
        bytes[76..80].copy_from_slice(&4_u32.to_le_bytes());
        assert_eq!(decode(&bytes, 10).unwrap().frames, vec![[0.25, -0.25]]);
        bytes[12..16].copy_from_slice(b"JUNK");
        assert!(decode(&bytes, 10).is_err());
    }
}
