//! PulseAudio native-protocol tagged-value framing ([`Payload`] writes commands, [`Reader`] reads
//! replies; command semantics live in [`super::protocol`]).
//! Every value carries a leading type tag, letting clients read known prefix fields across protocol
//! versions and leave trailing fields unread.

use std::fmt;

/// The channel every command and every answer travels on. The numbered
/// channels carry audio: the server gives a client one for each stream it
/// opens.
pub const CONTROL_CHANNEL: u32 = u32::MAX;

/// One packet's fixed header: how long the payload is, which channel it
/// belongs to, the two halves of an offset only a stream uses, and flags.
pub const HEADER_BYTES: usize = 20;

/// The index that names no object, which is how a command names its subject by
/// name instead — and how the server says a thing has no owner.
pub const INVALID_INDEX: u32 = u32::MAX;

/// The volume the sound server calls a hundred percent. Louder is expressible
/// and some machines are set that way, so nothing here clamps to it.
pub const NORMAL_VOLUME: u32 = 0x0001_0000;

const TAG_STRING: u8 = b't';
const TAG_STRING_NULL: u8 = b'N';
pub const TAG_U32: u8 = b'L';
const TAG_U8: u8 = b'B';
const TAG_U64: u8 = b'R';
const TAG_S64: u8 = b'r';
const TAG_SAMPLE_SPEC: u8 = b'a';
const TAG_ARBITRARY: u8 = b'x';
const TAG_TRUE: u8 = b'1';
const TAG_FALSE: u8 = b'0';
const TAG_TIMEVAL: u8 = b'T';
const TAG_USEC: u8 = b'U';
const TAG_CHANNEL_MAP: u8 = b'm';
const TAG_CVOLUME: u8 = b'v';
pub const TAG_PROPLIST: u8 = b'P';
const TAG_VOLUME: u8 = b'V';
pub const TAG_FORMAT_INFO: u8 = b'f';

/// The most channels one volume may carry. The protocol states the count in a
/// single byte, so this is its own ceiling rather than a limit a client picked.
pub const MAX_CHANNELS: usize = u8::MAX as usize;

/// The longest text, with its terminator, a reader keeps. A longer one is
/// left out and the description around it is read on, because any program can
/// give its stream a title of any length, and one title must not cost the
/// desktop its volume controls.
const MAX_PROPERTY_BYTES: usize = 64 * 1024;

/// The most properties one list may hold, for the same reason.
const MAX_PROPERTIES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError(String);

impl WireError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WireError {}

impl From<WireError> for std::io::Error {
    fn from(error: WireError) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

pub type WireResult<T> = Result<T, WireError>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleSpec {
    pub format: u8,
    pub channels: u8,
    pub rate: u32,
}

/// The fixed header in front of one packet: its length, its channel, and an
/// offset and flags of nothing. Frames written where the last ones stopped are
/// offset nothing relative to what is queued, which is seek mode zero.
#[must_use]
pub fn header(length: usize, channel: u32) -> [u8; HEADER_BYTES] {
    let mut header = [0u8; HEADER_BYTES];
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    header[0..4].copy_from_slice(&length.to_be_bytes());
    header[4..8].copy_from_slice(&channel.to_be_bytes());
    header
}

#[derive(Default)]
pub struct Payload(Vec<u8>);

impl Payload {
    #[must_use]
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// One raw byte. Every command a client sends is built out of the named
    /// values below; this is for writing a description the way a server would,
    /// which is what a test of a reader does.
    pub fn byte(&mut self, byte: u8) {
        self.0.push(byte);
    }

    pub fn append(&mut self, other: &Self) {
        self.0.extend_from_slice(&other.0);
    }

    /// Values already written elsewhere, copied as they are: the rest of a
    /// command passed on after its front was read.
    pub fn raw(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    pub fn u32(&mut self, value: u32) {
        self.0.push(TAG_U32);
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    pub fn u8(&mut self, value: u8) {
        self.0.push(TAG_U8);
        self.0.push(value);
    }

    pub fn string(&mut self, text: &str) {
        self.0.push(TAG_STRING);
        self.0.extend_from_slice(text.as_bytes());
        self.0.push(0);
    }

    /// An opaque server identifier, preserved byte for byte.
    pub fn string_bytes(&mut self, bytes: &[u8]) {
        self.byte(TAG_STRING);
        self.0.extend_from_slice(bytes);
        self.byte(0);
    }

    pub fn timeval(&mut self, seconds: u32, micros: u32) {
        self.byte(TAG_TIMEVAL);
        self.0.extend_from_slice(&seconds.to_be_bytes());
        self.0.extend_from_slice(&micros.to_be_bytes());
    }

    pub fn s64(&mut self, value: i64) {
        self.byte(TAG_S64);
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    pub fn usec(&mut self, value: u64) {
        self.byte(TAG_USEC);
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.byte(TAG_U64);
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    /// The empty tag a server and a client both state where a name they have
    /// none for belongs: a command naming its subject by index states this in
    /// the name's place.
    pub fn no_string(&mut self) {
        self.0.push(TAG_STRING_NULL);
    }

    pub fn arbitrary(&mut self, bytes: &[u8]) {
        self.0.push(TAG_ARBITRARY);
        let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.0.extend_from_slice(&length.to_be_bytes());
        self.0.extend_from_slice(bytes);
    }

    pub fn boolean(&mut self, value: bool) {
        self.0.push(if value { TAG_TRUE } else { TAG_FALSE });
    }

    /// One entry of a property list: what it is called, how long the value is,
    /// and the value as the bytes it really is, terminator included.
    pub fn property(&mut self, name: &str, value: &str) {
        self.string(name);
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        self.u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.arbitrary(&bytes);
    }

    /// One entry of a property list whose name and value are bytes already
    /// read off the wire, the value with whatever terminator it carried.
    pub fn property_bytes(&mut self, name: &[u8], value: &[u8]) {
        self.string_bytes(name);
        self.u32(u32::try_from(value.len()).unwrap_or(u32::MAX));
        self.arbitrary(value);
    }

    pub fn open_property_list(&mut self) {
        self.0.push(TAG_PROPLIST);
    }

    pub fn close_property_list(&mut self) {
        self.0.push(TAG_STRING_NULL);
    }

    /// The front of one format description: its tag and its encoding. Its
    /// property list follows.
    pub fn open_format_info(&mut self, encoding: u8) {
        self.0.push(TAG_FORMAT_INFO);
        self.u8(encoding);
    }

    pub fn sample_spec(&mut self, spec: SampleSpec) {
        self.0.push(TAG_SAMPLE_SPEC);
        self.0.push(spec.format);
        self.0.push(spec.channels);
        self.0.extend_from_slice(&spec.rate.to_be_bytes());
    }

    /// Which speaker each channel is meant for, as the server's own position
    /// numbers.
    pub fn channel_map(&mut self, positions: &[u8]) {
        self.0.push(TAG_CHANNEL_MAP);
        let count = positions.len().min(MAX_CHANNELS);
        self.0.push(u8::try_from(count).unwrap_or(u8::MAX));
        self.0.extend_from_slice(&positions[..count]);
    }

    pub fn cvolume(&mut self, channels: &[u32]) {
        self.0.push(TAG_CVOLUME);
        self.0
            .push(u8::try_from(channels.len().min(MAX_CHANNELS)).unwrap_or(u8::MAX));
        for channel in channels.iter().take(MAX_CHANNELS) {
            self.0.extend_from_slice(&channel.to_be_bytes());
        }
    }

    #[must_use]
    pub fn framed(&self) -> Vec<u8> {
        let mut framed = Vec::with_capacity(HEADER_BYTES + self.0.len());
        framed.extend_from_slice(&header(self.0.len(), CONTROL_CHANNEL));
        framed.extend_from_slice(&self.0);
        framed
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub const fn over(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    #[must_use]
    pub const fn consumed(&self) -> usize {
        self.at
    }

    /// Whether all payload bytes were read; trailing unread fields are valid because newer protocol
    /// versions append fields that clients intentionally ignore.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn take(&mut self, count: usize) -> WireResult<&'a [u8]> {
        let taken = self
            .bytes
            .get(self.at..self.at.saturating_add(count))
            .ok_or_else(|| WireError::new("the sound server ended a value early"))?;
        self.at += count;
        Ok(taken)
    }

    fn take_one(&mut self) -> WireResult<u8> {
        Ok(*self.take(1)?.first().expect("one byte was taken"))
    }

    fn expect(&mut self, expected: u8) -> WireResult<()> {
        let tag = self.take_one()?;
        if tag != expected {
            return Err(WireError::new(format!(
                "the sound server stated a {} where a {} belongs",
                char::from(tag),
                char::from(expected)
            )));
        }
        Ok(())
    }

    pub fn u32(&mut self) -> WireResult<u32> {
        self.expect(TAG_U32)?;
        Ok(u32::from_be_bytes(
            self.take(4)?.try_into().expect("four bytes are four bytes"),
        ))
    }

    pub fn s64(&mut self) -> WireResult<i64> {
        self.expect(TAG_S64)?;
        Ok(i64::from_be_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    pub fn string_bytes(&mut self) -> WireResult<Option<&'a [u8]>> {
        self.bytestring()
    }

    pub fn is_empty(&self) -> bool {
        self.at == self.bytes.len()
    }

    pub fn u8(&mut self) -> WireResult<u8> {
        self.expect(TAG_U8)?;
        self.take_one()
    }

    /// A volume in the server's own units, which is a `u32` under its own tag
    /// rather than under the ordinary one.
    pub fn volume(&mut self) -> WireResult<u32> {
        self.expect(TAG_VOLUME)?;
        Ok(u32::from_be_bytes(
            self.take(4)?.try_into().expect("four bytes are four bytes"),
        ))
    }

    /// The wire timestamps, for validation and correlation. Callers need not
    /// interpret either field as a clock.
    pub fn timeval(&mut self) -> WireResult<(u32, u32)> {
        self.expect(TAG_TIMEVAL)?;
        let seconds = u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes"));
        let micros = u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes"));
        if micros >= 1_000_000 {
            return Err(WireError::new("invalid wire timeval"));
        }
        Ok((seconds, micros))
    }

    pub fn usec(&mut self) -> WireResult<u64> {
        self.expect(TAG_USEC)?;
        Ok(u64::from_be_bytes(
            self.take(8)?.try_into().expect("eight bytes are eight"),
        ))
    }

    /// One string, or nothing for the empty tag a server states where a name
    /// it has none for belongs — or when the text is at least
    /// `MAX_PROPERTY_BYTES` bytes long, so one over-long stream name never
    /// reaches a window heading.
    pub fn string(&mut self) -> WireResult<Option<String>> {
        Ok(self
            .bytestring()?
            .filter(|bytes| bytes.len() < MAX_PROPERTY_BYTES)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned()))
    }

    pub fn named(&mut self, what: &str) -> WireResult<String> {
        self.string()?
            .ok_or_else(|| WireError::new(format!("the sound server named no {what}")))
    }

    fn bytestring(&mut self) -> WireResult<Option<&'a [u8]>> {
        let tag = self.take_one()?;
        if tag == TAG_STRING_NULL {
            return Ok(None);
        }
        if tag != TAG_STRING {
            return Err(WireError::new(format!(
                "the sound server stated a {} where a string belongs",
                char::from(tag)
            )));
        }
        let length = self.bytes[self.at..]
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| WireError::new("the sound server sent a string that never ends"))?;
        let text = self.take(length)?;
        self.take(1)?;
        Ok(Some(text))
    }

    pub fn boolean(&mut self) -> WireResult<bool> {
        match self.take_one()? {
            TAG_TRUE => Ok(true),
            TAG_FALSE => Ok(false),
            tag => Err(WireError::new(format!(
                "the sound server stated a {} where a flag belongs",
                char::from(tag)
            ))),
        }
    }

    pub fn sample_spec(&mut self) -> WireResult<SampleSpec> {
        self.expect(TAG_SAMPLE_SPEC)?;
        let format = self.take_one()?;
        let channels = self.take_one()?;
        let rate = u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes are four"));
        Ok(SampleSpec {
            format,
            channels,
            rate,
        })
    }

    /// Which speaker each channel is meant for, as the server's own position
    /// numbers.
    pub fn channel_map(&mut self) -> WireResult<Vec<u8>> {
        self.expect(TAG_CHANNEL_MAP)?;
        let channels = usize::from(self.take_one()?);
        Ok(self.take(channels)?.to_vec())
    }

    pub fn cvolume(&mut self) -> WireResult<Vec<u32>> {
        self.expect(TAG_CVOLUME)?;
        let channels = usize::from(self.take_one()?);
        (0..channels)
            .map(|_| {
                Ok(u32::from_be_bytes(
                    self.take(4)?.try_into().expect("four bytes are four bytes"),
                ))
            })
            .collect()
    }

    /// A property list, kept as the pairs a client looks names up in.
    ///
    /// Values are text on this protocol by convention rather than by rule, and
    /// a device that states one as raw bytes is not a device a window refuses
    /// to draw: whatever is not text is replaced, over-long values are left
    /// out, and the name beside them is still the name.
    pub fn property_list(&mut self) -> WireResult<Vec<(String, String)>> {
        let mut properties = Vec::new();
        self.each_property(|name, value| {
            if properties.len() < MAX_PROPERTIES {
                // The value carries its own terminator, which is not part of
                // the text.
                let text = value.strip_suffix(&[0]).unwrap_or(value);
                properties.push((
                    String::from_utf8_lossy(name).into_owned(),
                    String::from_utf8_lossy(text).into_owned(),
                ));
            }
        })?;
        Ok(properties)
    }

    /// Reads a property list entry by entry, handing each name and value, as
    /// the raw bytes they are, to `each`.
    ///
    /// Like [`Self::property_list`], this leaves out values larger than
    /// `MAX_PROPERTY_BYTES`; unlike it, this keeps no entries of its own, so
    /// it takes any number of them.
    ///
    /// # Errors
    /// When the list is malformed or ends early.
    pub fn each_property(&mut self, mut each: impl FnMut(&'a [u8], &'a [u8])) -> WireResult<()> {
        self.expect(TAG_PROPLIST)?;
        loop {
            let Some(name) = self.bytestring()? else {
                return Ok(());
            };
            let length = self.u32()?;
            self.expect(TAG_ARBITRARY)?;
            let stated = u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes"));
            if stated != length {
                return Err(WireError::new(
                    "a property list stated a property with two different lengths",
                ));
            }
            let length = usize::try_from(stated)
                .map_err(|_| WireError::new("a property list stated an impossible property"))?;
            let value = self.take(length)?;
            if length <= MAX_PROPERTY_BYTES {
                each(name, value);
            }
        }
    }

    pub fn peek_tag(&self) -> WireResult<u8> {
        self.bytes
            .get(self.at)
            .copied()
            .ok_or_else(|| WireError::new("the sound server ended a value early"))
    }

    /// Reads a `TAG_FORMAT_INFO` encoding byte, leaving its following property list unread.
    pub fn format_info_encoding(&mut self) -> WireResult<u8> {
        self.expect(TAG_FORMAT_INFO)?;
        self.u8()
    }

    pub fn skip_format_info(&mut self) -> WireResult<()> {
        self.expect(TAG_FORMAT_INFO)?;
        self.u8()?;
        self.property_list().map(|_| ())
    }

    pub fn skip_value(&mut self) -> WireResult<()> {
        let tag = self.take_one()?;
        match tag {
            TAG_STRING_NULL | TAG_TRUE | TAG_FALSE => Ok(()),
            TAG_U8 => self.take(1).map(|_| ()),
            TAG_U32 | TAG_VOLUME => self.take(4).map(|_| ()),
            TAG_U64 | TAG_S64 | TAG_USEC | TAG_TIMEVAL => self.take(8).map(|_| ()),
            TAG_SAMPLE_SPEC => self.take(6).map(|_| ()),
            TAG_STRING => {
                let length = self.bytes[self.at..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or_else(|| {
                        WireError::new("the sound server sent a string that never ends")
                    })?;
                self.take(length + 1).map(|_| ())
            }
            TAG_ARBITRARY => {
                let length = usize::try_from(u32::from_be_bytes(
                    self.take(4)?.try_into().expect("four bytes are four bytes"),
                ))
                .map_err(|_| WireError::new("the sound server stated an impossible value"))?;
                self.take(length).map(|_| ())
            }
            TAG_CHANNEL_MAP => {
                let channels = usize::from(self.take_one()?);
                self.take(channels).map(|_| ())
            }
            TAG_CVOLUME => {
                let channels = usize::from(self.take_one()?);
                self.take(channels * 4).map(|_| ())
            }
            TAG_PROPLIST => {
                self.at -= 1;
                self.property_list().map(|_| ())
            }
            TAG_FORMAT_INFO => {
                self.at -= 1;
                self.skip_format_info()
            }
            other => Err(WireError::new(format!(
                "the sound server stated a {} no client has a length for",
                char::from(other)
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        header, Payload, Reader, SampleSpec, CONTROL_CHANNEL, HEADER_BYTES, NORMAL_VOLUME,
    };

    #[test]
    fn a_framed_command_states_its_own_length_and_the_control_channel() {
        let mut payload = Payload::new();
        payload.u32(21);
        payload.u32(7);
        let framed = payload.framed();
        assert_eq!(framed.len(), HEADER_BYTES + 10);
        assert_eq!(u32::from_be_bytes(framed[..4].try_into().unwrap()), 10);
        assert_eq!(
            u32::from_be_bytes(framed[4..8].try_into().unwrap()),
            CONTROL_CHANNEL
        );
        // The offset a stream would seek by, and the seek mode: frames go
        // where the last ones stopped.
        assert_eq!(&framed[8..20], &[0u8; 12]);
        assert_eq!(&framed[HEADER_BYTES..], payload.bytes());
    }

    #[test]
    fn a_packet_of_frames_says_how_long_it_is_and_which_stream_it_is_on() {
        let plain = header(1_024, 3);
        assert_eq!(u32::from_be_bytes(plain[0..4].try_into().unwrap()), 1_024);
        assert_eq!(u32::from_be_bytes(plain[4..8].try_into().unwrap()), 3);
        assert_eq!(&plain[8..20], &[0u8; 12], "no seek, in mode zero");
    }

    #[test]
    fn a_value_is_written_the_way_the_protocol_reads_it() {
        let mut payload = Payload::new();
        payload.u32(0x0102_0304);
        assert_eq!(
            payload.bytes(),
            [b'L', 1, 2, 3, 4],
            "numbers are big end first"
        );

        let mut payload = Payload::new();
        payload.boolean(true);
        payload.boolean(false);
        payload.u8(9);
        assert_eq!(payload.bytes(), [b'1', b'0', b'B', 9]);

        let mut payload = Payload::new();
        payload.sample_spec(SampleSpec {
            format: 3,
            channels: 2,
            rate: 44_100,
        });
        assert_eq!(payload.bytes(), [b'a', 3, 2, 0, 0, 0xAC, 0x44]);

        let mut payload = Payload::new();
        payload.channel_map(&[1, 2]);
        assert_eq!(payload.bytes(), [b'm', 2, 1, 2]);

        let mut payload = Payload::new();
        payload.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME]);
        assert_eq!(payload.bytes(), [b'v', 2, 0, 1, 0, 0, 0, 1, 0, 0]);

        let mut payload = Payload::new();
        payload.property("media.role", "music");
        assert_eq!(
            payload.bytes(),
            [
                b"t".as_slice(),
                b"media.role\0",
                &[b'L', 0, 0, 0, 6],
                &[b'x', 0, 0, 0, 6],
                b"music\0",
            ]
            .concat(),
            "a property is its name, its length, and its terminated value"
        );
    }

    #[test]
    fn every_value_reads_back_as_the_value_written() {
        let mut payload = Payload::new();
        payload.u32(0x0102_0304);
        payload.u8(7);
        payload.string("front-left");
        payload.no_string();
        payload.boolean(true);
        payload.boolean(false);
        payload.sample_spec(SampleSpec {
            format: 3,
            channels: 1,
            rate: 48_000,
        });
        payload.channel_map(&[0]);
        payload.cvolume(&[65536, 32768]);
        payload.open_property_list();
        payload.property("application.name", "Firefox");
        payload.property("media.name", "Ein Lied");
        payload.close_property_list();

        let mut reader = Reader::over(payload.bytes());
        assert_eq!(reader.u32().unwrap(), 0x0102_0304);
        assert_eq!(reader.u8().unwrap(), 7);
        assert_eq!(reader.string().unwrap().as_deref(), Some("front-left"));
        assert_eq!(reader.string().unwrap(), None);
        assert!(reader.boolean().unwrap());
        assert!(!reader.boolean().unwrap());
        assert_eq!(
            reader.sample_spec().unwrap(),
            SampleSpec {
                format: 3,
                channels: 1,
                rate: 48_000,
            }
        );
        assert_eq!(reader.channel_map().unwrap(), vec![0]);
        assert_eq!(reader.cvolume().unwrap(), vec![65536, 32768]);
        assert_eq!(
            reader.property_list().unwrap(),
            vec![
                ("application.name".to_owned(), "Firefox".to_owned()),
                ("media.name".to_owned(), "Ein Lied".to_owned()),
            ]
        );
        assert!(reader.is_finished());
    }

    /// Exactly the bytes a running PulseAudio 16.1 states a sample
    /// specification and a stereo channel map in.
    #[test]
    fn a_real_sample_specification_reads_as_what_it_describes() {
        let bytes = [
            b'a', 0x03, 0x02, 0x00, 0x00, 0xac, 0x44, b'm', 0x02, 0x01, 0x02,
        ];
        let mut reader = Reader::over(&bytes);
        assert_eq!(
            reader.sample_spec().unwrap(),
            SampleSpec {
                format: 3,
                channels: 2,
                rate: 44100,
            }
        );
        assert_eq!(reader.channel_map().unwrap(), vec![1, 2]);
        assert!(reader.is_finished());
    }

    #[test]
    fn a_value_of_any_kind_can_be_stepped_over_without_being_read() {
        let mut payload = Payload::new();
        payload.u32(5);
        payload.string("skip me");
        payload.no_string();
        payload.boolean(true);
        payload.cvolume(&[1, 2, 3]);
        payload.open_property_list();
        payload.property("device.bus", "usb");
        payload.close_property_list();
        payload.u32(9);

        let mut reader = Reader::over(payload.bytes());
        for _ in 0..6 {
            reader.skip_value().expect("a value of a known length");
        }
        assert_eq!(reader.u32().unwrap(), 9);
        assert!(reader.is_finished());
    }

    #[test]
    fn a_truncated_value_is_refused_rather_than_guessed_at() {
        let mut payload = Payload::new();
        payload.u32(1);
        let mut bytes = payload.bytes().to_vec();
        bytes.truncate(3);
        assert!(Reader::over(&bytes).u32().is_err());

        let mut wrong = Payload::new();
        wrong.string("not a number");
        assert!(Reader::over(wrong.bytes()).u32().is_err());

        let mut reader = Reader::over(&[b'x', 0, 0, 0, 1, 9]);
        assert!(
            reader.u32().is_err(),
            "something that is not a number is refused rather than read as one"
        );
    }

    #[test]
    fn an_overlong_text_is_left_out_and_the_rest_is_read() {
        let overlong = "a".repeat(super::MAX_PROPERTY_BYTES);
        let kept = "b".repeat(super::MAX_PROPERTY_BYTES - 1);
        assert_eq!(overlong.len(), 65_536);
        assert_eq!(kept.len(), 65_535);

        let mut payload = Payload::new();
        payload.string(&overlong);
        payload.string(&kept);
        payload.open_property_list();
        payload.property("application.name", "Player");
        payload.property("media.name", &overlong);
        payload.property("media.title", &kept);
        payload.property("media.role", "music");
        payload.close_property_list();
        payload.u32(42);

        let mut reader = Reader::over(payload.bytes());
        assert_eq!(reader.string().unwrap(), None);
        assert_eq!(reader.string().unwrap(), Some(kept.clone()));
        assert_eq!(
            reader.property_list().unwrap(),
            vec![
                ("application.name".to_owned(), "Player".to_owned()),
                ("media.title".to_owned(), kept),
                ("media.role".to_owned(), "music".to_owned()),
            ]
        );
        assert_eq!(reader.u32().unwrap(), 42);
        assert!(reader.is_finished());

        let mut skipping = Reader::over(payload.bytes());
        for _ in 0..3 {
            skipping.skip_value().unwrap();
        }
        assert_eq!(skipping.u32().unwrap(), 42);
        assert!(skipping.is_finished());
    }

    #[test]
    fn a_property_list_that_never_ends_is_refused() {
        let mut payload = Payload::new();
        payload.open_property_list();
        payload.property("device.description", "Speakers");
        assert!(Reader::over(payload.bytes()).property_list().is_err());

        let mut overlong = Payload::new();
        overlong.open_property_list();
        overlong.property("media.title", &"t".repeat(super::MAX_PROPERTY_BYTES + 1024));
        overlong.close_property_list();
        let cut = &overlong.bytes()[..overlong.bytes().len() - 512];
        assert!(Reader::over(cut).property_list().is_err());
    }
}
