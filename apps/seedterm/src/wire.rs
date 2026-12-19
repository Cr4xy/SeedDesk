//! Wire format for tab_handoff snapshots: fixed-width little-endian integers and length-prefixed
//! byte strings. Every count is checked against remaining bytes before allocation so a forged
//! length cannot trigger a huge allocation.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl fmt::Display for Malformed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "the carried tab arrived damaged ({})", self.0)
    }
}

impl std::error::Error for Malformed {}

pub type Result<T> = std::result::Result<T, Malformed>;

#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    pub fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn usize(&mut self, value: usize) {
        self.u64(value as u64);
    }

    pub fn char(&mut self, value: char) {
        self.u32(u32::from(value));
    }

    pub fn bytes(&mut self, value: &[u8]) {
        self.usize(value.len());
        self.bytes.extend_from_slice(value);
    }

    pub fn str(&mut self, value: &str) {
        self.bytes(value.as_bytes());
    }

    pub fn option<T>(&mut self, value: Option<T>, mut write: impl FnMut(&mut Self, T)) {
        match value {
            Some(value) => {
                self.bool(true);
                write(self, value);
            }
            None => self.bool(false),
        }
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn finish(&self) -> Result<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(Malformed("bytes after the end"))
        }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        if count > self.bytes.len() {
            return Err(Malformed("cut short"));
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed("a yes-or-no that is neither")),
        }
    }

    pub fn u16(&mut self) -> Result<u16> {
        let mut value = [0; 2];
        value.copy_from_slice(self.take(2)?);
        Ok(u16::from_le_bytes(value))
    }

    pub fn u32(&mut self) -> Result<u32> {
        let mut value = [0; 4];
        value.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(value))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let mut value = [0; 8];
        value.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(value))
    }

    pub fn usize(&mut self) -> Result<usize> {
        usize::try_from(self.u64()?).map_err(|_| Malformed("a number too large"))
    }

    /// A count of items each at least `smallest` bytes long, checked against
    /// what is left so that nothing is reserved for items that are not there.
    pub fn count(&mut self, smallest: usize) -> Result<usize> {
        let count = self.usize()?;
        if count.saturating_mul(smallest.max(1)) > self.bytes.len() {
            return Err(Malformed("more items than bytes"));
        }
        Ok(count)
    }

    pub fn bounded(&mut self, smallest: usize, limit: usize) -> Result<usize> {
        let count = self.count(smallest)?;
        if count > limit {
            return Err(Malformed("more items than a tab can hold"));
        }
        Ok(count)
    }

    pub fn char(&mut self) -> Result<char> {
        char::from_u32(self.u32()?).ok_or(Malformed("a character that is none"))
    }

    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let length = self.usize()?;
        self.take(length)
    }

    pub fn string(&mut self) -> Result<String> {
        std::str::from_utf8(self.bytes()?)
            .map(str::to_owned)
            .map_err(|_| Malformed("text that is not UTF-8"))
    }

    pub fn option<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        if self.bool()? {
            read(self).map(Some)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Malformed, Reader, Writer};

    #[test]
    fn what_is_written_reads_back_and_nothing_more() {
        let mut writer = Writer::default();
        writer.u8(7);
        writer.bool(true);
        writer.u16(0xbeef);
        writer.u32(0xdead_beef);
        writer.u64(u64::MAX - 1);
        writer.char('é');
        writer.str("tab");
        writer.option(Some(3_u16), Writer::u16);
        writer.option(None::<u16>, Writer::u16);
        let bytes = writer.into_bytes();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8(), Ok(7));
        assert_eq!(reader.bool(), Ok(true));
        assert_eq!(reader.u16(), Ok(0xbeef));
        assert_eq!(reader.u32(), Ok(0xdead_beef));
        assert_eq!(reader.u64(), Ok(u64::MAX - 1));
        assert_eq!(reader.char(), Ok('é'));
        assert_eq!(reader.string().as_deref(), Ok("tab"));
        assert_eq!(reader.option(Reader::u16), Ok(Some(3)));
        assert_eq!(reader.option(Reader::u16), Ok(None));
        assert_eq!(reader.finish(), Ok(()));
    }

    #[test]
    fn a_length_longer_than_what_is_left_is_refused_before_anything_is_reserved() {
        let mut writer = Writer::default();
        writer.u64(u64::MAX / 2);
        let bytes = writer.into_bytes();
        assert!(Reader::new(&bytes).count(1).is_err());
        assert!(Reader::new(&bytes).bytes().is_err());
        let mut writer = Writer::default();
        writer.usize(3);
        writer.u8(0);
        let bytes = writer.into_bytes();
        assert_eq!(
            Reader::new(&bytes).bounded(1, 2),
            Err(Malformed("more items than bytes"))
        );
        assert!(Reader::new(&[2]).bool().is_err());
        assert!(Reader::new(&[0xff, 0xff, 0xff, 0xff]).char().is_err());
    }
}
