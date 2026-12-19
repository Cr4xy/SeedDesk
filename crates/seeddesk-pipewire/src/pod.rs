//! SPA pods: the self-describing values parameters travel in.
//!
//! [`Pod`] builds them as native-endian 32-bit words, padded to the eight
//! bytes every pod is aligned to; [`Object`] reads one object a peer sent
//! back, refusing anything that reaches past its own stated size.

use crate::ffi::{
    SPA_CHOICE_NONE, SPA_TYPE_CHOICE, SPA_TYPE_FRACTION, SPA_TYPE_ID, SPA_TYPE_INT,
    SPA_TYPE_OBJECT, SPA_TYPE_RECTANGLE,
};

/// A SPA pod built as native-endian 32-bit words, stored 8-byte aligned as
/// every pod must be.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pod {
    pub words: Vec<u32>,
}

impl Pod {
    pub fn primitive(kind: u32, body: &[u32]) -> Self {
        let mut words = vec![(body.len() * 4) as u32, kind];
        words.extend_from_slice(body);
        Self { words }.padded()
    }

    pub fn id(value: u32) -> Self {
        Self::primitive(SPA_TYPE_ID, &[value])
    }

    pub fn int(value: u32) -> Self {
        Self::primitive(SPA_TYPE_INT, &[value])
    }

    pub fn rectangle(width: u32, height: u32) -> Self {
        Self::primitive(SPA_TYPE_RECTANGLE, &[width, height])
    }

    pub fn fraction(numerator: u32, denominator: u32) -> Self {
        Self::primitive(SPA_TYPE_FRACTION, &[numerator, denominator])
    }

    /// A choice of `choice` over values of one 4-byte `child` type; the
    /// first value is the default.
    pub fn choice(choice: u32, child: u32, values: &[u32]) -> Self {
        Self::choice_of(choice, child, 1, values)
    }

    /// A choice over values of `child`, each `child_words` 32-bit words long
    /// and laid one after another in `values`: a rectangle or a fraction is
    /// two. The first value is the default.
    pub fn choice_of(choice: u32, child: u32, child_words: u32, values: &[u32]) -> Self {
        let mut body = vec![choice, 0, child_words * 4, child];
        body.extend_from_slice(values);
        Self::primitive(SPA_TYPE_CHOICE, &body)
    }

    pub fn object(kind: u32, id: u32, properties: &[(u32, Pod)]) -> Self {
        let mut body = vec![kind, id];
        for (key, value) in properties {
            body.extend_from_slice(&[*key, 0]);
            body.extend_from_slice(&value.words);
        }
        Self::primitive(SPA_TYPE_OBJECT, &body)
    }

    fn padded(mut self) -> Self {
        if !self.words.len().is_multiple_of(2) {
            self.words.push(0);
        }
        self
    }

    /// The pod in memory PipeWire can read: 8-byte aligned words.
    pub fn aligned(&self) -> Vec<u64> {
        self.words
            .chunks(2)
            .map(|pair| {
                let mut bytes = [0_u8; 8];
                bytes[..4].copy_from_slice(&pair[0].to_ne_bytes());
                bytes[4..].copy_from_slice(&pair.get(1).copied().unwrap_or(0).to_ne_bytes());
                u64::from_ne_bytes(bytes)
            })
            .collect()
    }
}

/// One object pod a peer sent: its object type, its parameter id and every
/// property, read once and bounded by the object's own header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object<'a> {
    pub kind: u32,
    pub id: u32,
    pub properties: Vec<Property<'a>>,
}

/// One property of an [`Object`]: its key and flags, and its value pod's
/// stated size, type and padded body words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Property<'a> {
    pub key: u32,
    pub flags: u32,
    pub size: u32,
    pub kind: u32,
    pub body: &'a [u32],
}

impl<'a> Object<'a> {
    /// Refuses properties not sized in whole 32-bit words (sufficient for raw video negotiation).
    pub fn read(words: &'a [u32]) -> Option<Self> {
        let (&size, &kind) = (words.first()?, words.get(1)?);
        let end = 2_usize.checked_add(usize::try_from(size).ok()? / 4)?;
        if size < 8 || !size.is_multiple_of(4) || kind != SPA_TYPE_OBJECT || words.len() < end {
            return None;
        }
        let (object_kind, id) = (*words.get(2)?, *words.get(3)?);
        let mut properties = Vec::new();
        let mut at = 4;
        while at < end {
            let header = words.get(at..at.checked_add(4)?.min(end))?;
            let [key, flags, value_size, value_kind] = *header else {
                return None;
            };
            if !value_size.is_multiple_of(4) {
                return None;
            }
            let value_words = usize::try_from(value_size)
                .ok()?
                .div_ceil(8)
                .checked_mul(2)?;
            let next = at.checked_add(4)?.checked_add(value_words)?;
            if next > end {
                return None;
            }
            properties.push(Property {
                key,
                flags,
                size: value_size,
                kind: value_kind,
                body: &words[at + 4..next],
            });
            at = next;
        }
        Some(Self {
            kind: object_kind,
            id,
            properties,
        })
    }

    /// The one property under `key`; none when it is absent or appears more
    /// than once, which no fixed format does.
    pub fn only(&self, key: u32) -> Option<Option<&Property<'a>>> {
        let mut found = self
            .properties
            .iter()
            .filter(|property| property.key == key);
        let first = found.next();
        found.next().is_none().then_some(first)
    }
}

impl Property<'_> {
    /// SPA fixation sets choice kind to None without truncating trailing slots; slot 0 is the fixed
    /// value.
    pub fn fixed_id(&self) -> Option<u32> {
        self.fixed(SPA_TYPE_ID, 1).map(|value| value[0])
    }

    /// The width and height a fixed rectangle property holds.
    pub fn fixed_rectangle(&self) -> Option<(u32, u32)> {
        self.fixed(SPA_TYPE_RECTANGLE, 2)
            .map(|value| (value[0], value[1]))
    }

    /// The numerator and denominator a fixed fraction property holds.
    pub fn fixed_fraction(&self) -> Option<(u32, u32)> {
        self.fixed(SPA_TYPE_FRACTION, 2)
            .map(|value| (value[0], value[1]))
    }

    fn fixed(&self, kind: u32, words: usize) -> Option<&[u32]> {
        let bytes = u32::try_from(words * 4).ok()?;
        if self.kind == kind && self.size == bytes {
            return self.body.get(..words);
        }
        if self.kind == SPA_TYPE_CHOICE
            && self.size >= 16 + bytes
            && self.body.get(..4)? == [SPA_CHOICE_NONE, 0, bytes, kind]
        {
            return self.body.get(4..4 + words);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::{SPA_CHOICE_ENUM, SPA_CHOICE_RANGE, SPA_TYPE_OBJECT_FORMAT};

    #[test]
    fn primitives_are_padded_to_eight_bytes_and_count_their_body() {
        assert_eq!(Pod::id(7).words, [4, SPA_TYPE_ID, 7, 0]);
        assert_eq!(Pod::rectangle(4, 2).words, [8, SPA_TYPE_RECTANGLE, 4, 2]);
        assert_eq!(Pod::fraction(30, 1).words, [8, SPA_TYPE_FRACTION, 30, 1]);
        let choice = Pod::choice(SPA_CHOICE_ENUM, SPA_TYPE_ID, &[1, 1, 2]);
        assert_eq!(
            choice.words,
            [
                28,
                SPA_TYPE_CHOICE,
                SPA_CHOICE_ENUM,
                0,
                4,
                SPA_TYPE_ID,
                1,
                1,
                2,
                0
            ]
        );
        let range = Pod::choice_of(
            SPA_CHOICE_RANGE,
            SPA_TYPE_RECTANGLE,
            2,
            &[640, 480, 1, 1, 4096, 4096],
        );
        assert_eq!(
            &range.words[..6],
            &[
                40,
                SPA_TYPE_CHOICE,
                SPA_CHOICE_RANGE,
                0,
                8,
                SPA_TYPE_RECTANGLE
            ]
        );
        assert_eq!(range.aligned().len() * 2, range.words.len());
    }

    #[test]
    fn objects_read_back_exactly_as_they_were_built() {
        let pod = Pod::object(
            SPA_TYPE_OBJECT_FORMAT,
            4,
            &[
                (1, Pod::id(2)),
                (0x20003, Pod::rectangle(320, 240)),
                (
                    0x20001,
                    Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, &[23, 4, 7]),
                ),
                (
                    0x20004,
                    Pod::choice_of(SPA_CHOICE_NONE, SPA_TYPE_FRACTION, 2, &[30, 1, 15, 1]),
                ),
            ],
        );
        let object = Object::read(&pod.words).expect("a whole object");
        assert_eq!((object.kind, object.id), (SPA_TYPE_OBJECT_FORMAT, 4));
        assert_eq!(object.properties.len(), 4);
        assert_eq!(object.properties[0].fixed_id(), Some(2));
        assert_eq!(object.properties[1].fixed_rectangle(), Some((320, 240)));
        assert_eq!(object.properties[2].fixed_id(), Some(23));
        assert_eq!(object.properties[3].fixed_fraction(), Some((30, 1)));
        assert_eq!(object.only(0x20003).unwrap().unwrap().key, 0x20003);
        assert_eq!(object.only(99), Some(None));
    }

    #[test]
    fn a_negotiable_or_mistyped_value_is_not_fixed() {
        for value in [
            Pod::choice(SPA_CHOICE_ENUM, SPA_TYPE_ID, &[4, 4]),
            Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_INT, &[4]),
            Pod::int(4),
            Pod::primitive(SPA_TYPE_ID, &[4, 4]),
        ] {
            let pod = Pod::object(SPA_TYPE_OBJECT_FORMAT, 4, &[(1, value)]);
            let object = Object::read(&pod.words).unwrap();
            assert_eq!(object.properties[0].fixed_id(), None);
        }
        let pod = Pod::object(
            SPA_TYPE_OBJECT_FORMAT,
            4,
            &[(1, Pod::id(4)), (1, Pod::id(4))],
        );
        assert_eq!(Object::read(&pod.words).unwrap().only(1), None);
    }

    #[test]
    fn objects_reaching_past_themselves_are_refused() {
        let pod = Pod::object(SPA_TYPE_OBJECT_FORMAT, 4, &[(1, Pod::id(2))]).words;
        assert!(Object::read(&pod[..pod.len() - 1]).is_none());
        let mut short = pod.clone();
        short[0] -= 4;
        assert!(Object::read(&short).is_none());
        let mut odd = pod.clone();
        odd[6] = 5;
        assert!(Object::read(&odd).is_none());
        assert!(Object::read(&Pod::id(2).words).is_none());
        assert!(Object::read(&[]).is_none());
    }
}
