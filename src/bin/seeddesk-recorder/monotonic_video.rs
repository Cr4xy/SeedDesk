//! A bounded streaming Matroska envelope for the recorder's existing RGBA pipe.
//!
//! RFC 9559's V_UNCOMPRESSED track and SimpleBlocks carry elapsed monotonic
//! milliseconds. No frame is buffered here: the encoder receives the same raw
//! bytes, with an explicit timestamp at each frame boundary. In particular,
//! FFmpeg must never replace these timestamps with the machine's civil clock.
use std::{
    io::{self, Write},
    time::Duration,
};

pub(super) struct VideoStream<W, F> {
    sink: W,
    clock: F,
    header: Option<Vec<u8>>,
    frame_bytes: usize,
    remaining: usize,
    last_millis: u64,
}

fn element_header(id: u32, size: u64) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(3);
    let mut output = bytes[first..].to_vec();
    // An eight-byte EBML size; all our elements are smaller than 2^56 - 1.
    output.extend_from_slice(&(size | (1 << 56)).to_be_bytes());
    output
}
fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut output = element_header(id, payload.len() as u64);
    output.extend_from_slice(payload);
    output
}
fn integer(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}
fn header(width: u64, height: u64, frame_rate: u64) -> Vec<u8> {
    let ebml = [
        integer(0x4286, 1),
        integer(0x42f7, 1),
        integer(0x42f2, 4),
        integer(0x42f3, 8),
        element(0x4282, b"matroska"),
        integer(0x4287, 4),
        integer(0x4285, 2),
    ]
    .concat();
    let mut output = element(0x1a45dfa3, &ebml);
    // Segment, unknown length: this is a pipe and needs neither seeking nor an index.
    output.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ]);
    output.extend(element(
        0x1549a966,
        &[
            integer(0x2ad7b1, 1_000_000),
            element(0x4d80, b"SeedDesk"),
            element(0x5741, b"SeedDesk"),
        ]
        .concat(),
    ));
    let video = [
        integer(0xb0, width),
        integer(0xba, height),
        element(0x2eb524, b"RGBA"),
    ]
    .concat();
    let track = [
        integer(0xd7, 1),
        integer(0x73c5, 1),
        integer(0x83, 1),
        integer(0x23e383, 1_000_000_000 / frame_rate),
        element(0x86, b"V_UNCOMPRESSED"),
        element(0xe0, &video),
    ]
    .concat();
    output.extend(element(0x1654ae6b, &element(0xae, &track)));
    output
}
/// The stream's fixed shape in bytes: its header, then frames that each take
/// the same length, envelope included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub(super) header: u64,
    pub(super) frame: u64,
}

impl Layout {
    pub(super) fn of(width: u64, height: u64, frame_rate: u64) -> Self {
        let envelope = element_header(0x1f43b675, 0).len()
            + integer(0xe7, 0).len()
            + element_header(0xa3, 0).len()
            + 4;
        Self {
            header: header(width, height, frame_rate).len() as u64,
            frame: envelope as u64 + width * height * 4,
        }
    }
}

impl<W: Write, F: FnMut() -> Duration> VideoStream<W, F> {
    pub(super) fn new(
        sink: W,
        width: u64,
        height: u64,
        frame_rate: u64,
        clock: F,
    ) -> io::Result<Self> {
        if !(2..=16_384).contains(&width)
            || !(2..=16_384).contains(&height)
            || !(1..=60).contains(&frame_rate)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid capture shape",
            ));
        }
        let frame_bytes = usize::try_from(width * height * 4).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "capture shape is too large")
        })?;
        Ok(Self {
            sink,
            clock,
            header: Some(header(width, height, frame_rate)),
            frame_bytes,
            remaining: 0,
            last_millis: 0,
        })
    }
}
impl<W: Write, F: FnMut() -> Duration> Write for VideoStream<W, F> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        if let Some(header) = self.header.take() {
            self.sink.write_all(&header)?;
        }
        if self.remaining == 0 {
            let millis = u64::try_from((self.clock)().as_millis()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "capture duration overflow")
            })?;
            self.last_millis = millis.max(self.last_millis);
            let timestamp = integer(0xe7, self.last_millis);
            let block = element_header(0xa3, self.frame_bytes as u64 + 4);
            let cluster = element_header(
                0x1f43b675,
                (timestamp.len() + block.len() + 4 + self.frame_bytes) as u64,
            );
            self.sink.write_all(&cluster)?;
            self.sink.write_all(&timestamp)?;
            self.sink.write_all(&block)?;
            // Track 1, relative timestamp zero, key frame, no lacing.
            self.sink.write_all(&[0x81, 0, 0, 0x80])?;
            self.remaining = self.frame_bytes;
        }
        let count = self.sink.write(&input[..input.len().min(self.remaining)])?;
        self.remaining -= count;
        #[cfg(all(test, feature = "harness-clock"))]
        if self.remaining == 0 {
            super::native_tests::frame_accepted(self.last_millis)?;
        }
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}
