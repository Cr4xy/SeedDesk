//! A path saved as exactly the bytes it names.
//!
//! A Unix file name is any bytes but `/` and NUL, and nothing makes them
//! UTF-8. A `PathBuf` field saved the ordinary serde way refuses such a name
//! outright, so a document holding one could not be written at all. This
//! keeps every name exactly:
//!
//! ```
//! use std::path::PathBuf;
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Opened {
//!     #[serde(with = "seeddesk_app_storage::saved::unix_path")]
//!     path: PathBuf,
//! }
//! ```
//!
//! A name that is UTF-8 is written as the JSON string a plain `PathBuf` field
//! always wrote, so every document saved before reads unchanged and an
//! ordinary document looks as it always did. Any other name is written as an
//! array of its bytes, each 0 to 255. Reading takes either form back to the
//! same bytes. Anything else — a byte past 255, a negative or fractional
//! number, a nested array, an object — is refused with words saying what was
//! wrong; nothing is ever replaced by U+FFFD or read as some other name.

use std::ffi::OsString;
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use serde::de::{self, DeserializeSeed, Deserializer, SeqAccess, Unexpected, Visitor};
use serde::{Serialize, Serializer};

pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    match path.to_str() {
        Some(text) => serializer.serialize_str(text),
        None => path.as_os_str().as_bytes().serialize(serializer),
    }
}

/// Reads a path written by [`serialize`]: a string or an array of whole numbers from 0 to 255
/// (errors otherwise).
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    deserializer.deserialize_any(PathVisitor)
}

struct PathVisitor;

impl<'de> Visitor<'de> for PathVisitor {
    type Value = PathBuf;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a path, as a string or an array of its bytes")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<PathBuf, E> {
        Ok(PathBuf::from(text))
    }

    fn visit_string<E: de::Error>(self, text: String) -> Result<PathBuf, E> {
        Ok(PathBuf::from(text))
    }

    fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<PathBuf, E> {
        Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }

    fn visit_byte_buf<E: de::Error>(self, bytes: Vec<u8>) -> Result<PathBuf, E> {
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<PathBuf, A::Error> {
        // A path is at most a few thousand bytes; the hint only saves regrowing.
        let mut bytes = Vec::with_capacity(items.size_hint().unwrap_or(0).min(4096));
        while let Some(byte) = items.next_element_seed(PathByte)? {
            bytes.push(byte);
        }
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }
}

struct PathByte;

impl<'de> DeserializeSeed<'de> for PathByte {
    type Value = u8;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u8, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl Visitor<'_> for PathByte {
    type Value = u8;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a path byte, a whole number from 0 to 255")
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<u8, E> {
        u8::try_from(value).map_err(|_| E::invalid_value(Unexpected::Unsigned(value), &self))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<u8, E> {
        u8::try_from(value).map_err(|_| E::invalid_value(Unexpected::Signed(value), &self))
    }
}

#[cfg(test)]
mod tests {
    use crate::saved::{from_bytes, to_bytes, Format, Saved, Why};
    use serde::{Deserialize, Serialize};
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Opened {
        #[serde(with = "super")]
        path: PathBuf,
    }

    impl Saved for Opened {
        const FORMAT: Format = Format::versioned("schema", 1, 0).compact();
    }

    fn bytes_path(bytes: &[u8]) -> PathBuf {
        PathBuf::from(OsString::from_vec(bytes.to_vec()))
    }

    fn read(json: &str) -> Result<PathBuf, String> {
        serde_json::from_str::<Opened>(json)
            .map(|opened| opened.path)
            .map_err(|error| error.to_string())
    }

    /// Names that are not UTF-8: every lone byte from 0x80 up, a truncated
    /// sequence, an overlong encoding, an encoded surrogate, a byte past
    /// U+10FFFF, Latin-1 text and an embedded NUL beside them.
    fn non_utf8_names() -> Vec<Vec<u8>> {
        let mut names: Vec<Vec<u8>> = (0x80..=0xff_u8).map(|byte| vec![byte]).collect();
        names.extend([
            b"/home/someone/note-\xff.txt".to_vec(),
            b"/tmp/caf\xe9".to_vec(),
            b"\xe2\x82".to_vec(),
            b"\xc0\xaf".to_vec(),
            b"\xed\xa0\x80".to_vec(),
            b"\xf4\x90\x80\x80".to_vec(),
            b"a\0\xfe/b".to_vec(),
            (0..=255_u8).collect(),
        ]);
        names
    }

    #[test]
    fn every_non_utf8_name_round_trips_as_its_exact_bytes() {
        for name in non_utf8_names() {
            let path = bytes_path(&name);
            let json = serde_json::to_string(&Opened { path: path.clone() }).unwrap();
            let expected: Vec<String> = name.iter().map(u8::to_string).collect();
            assert_eq!(json, format!("{{\"path\":[{}]}}", expected.join(",")));
            assert_eq!(read(&json).unwrap().as_os_str().as_bytes(), name);
        }
    }

    #[test]
    fn a_utf8_name_is_written_as_the_string_a_plain_path_field_wrote() {
        for text in [
            "",
            "/",
            "/home/someone/notes.txt",
            "relative/ü €/😀",
            "a\0b",
        ] {
            let path = PathBuf::from(text);
            let ours = serde_json::to_string(&Opened { path: path.clone() }).unwrap();
            let plain = serde_json::to_string(&serde_json::json!({ "path": path })).unwrap();
            assert_eq!(ours, plain);
            assert_eq!(read(&ours).unwrap(), path);
        }
    }

    /// The two forms Notepad has ever written for a file tab's path: the
    /// string of a plain `PathBuf` field, and its own byte array for a name
    /// that is not UTF-8.
    #[test]
    fn both_historical_forms_read_back_exactly() {
        assert_eq!(
            read(r#"{"path":"/home/someone/notes.txt"}"#).unwrap(),
            Path::new("/home/someone/notes.txt")
        );
        assert_eq!(
            read(r#"{"path":"/tmp/caf\u00e9 \ud83d\ude00"}"#).unwrap(),
            Path::new("/tmp/café 😀")
        );
        assert_eq!(
            read("{\"path\":[47,116,109,112,47,255]}").unwrap(),
            bytes_path(b"/tmp/\xff")
        );
        // An array whose bytes happen to be UTF-8 is still exactly those bytes.
        assert_eq!(read("{\"path\":[97,98]}").unwrap(), Path::new("ab"));
        assert_eq!(read("{\"path\":[]}").unwrap(), Path::new(""));
    }

    #[test]
    fn malformed_values_are_refused_with_what_was_wrong() {
        for (json, words) in [
            ("{\"path\":[47,256]}", "integer `256`, expected a path byte"),
            ("{\"path\":[-1]}", "integer `-1`, expected a path byte"),
            (
                "{\"path\":[47.0]}",
                "floating point `47.0`, expected a path byte",
            ),
            ("{\"path\":[\"a\"]}", "string \"a\", expected a path byte"),
            ("{\"path\":[[47]]}", "sequence, expected a path byte"),
            ("{\"path\":[null]}", "null, expected a path byte"),
            ("{\"path\":[true]}", "boolean `true`, expected a path byte"),
            (
                "{\"path\":12}",
                "integer `12`, expected a path, as a string or an array",
            ),
            (
                "{\"path\":null}",
                "null, expected a path, as a string or an array",
            ),
            (
                "{\"path\":{\"Unix\":[47]}}",
                "map, expected a path, as a string or an array",
            ),
            (
                "{\"path\":true}",
                "boolean `true`, expected a path, as a string or an array",
            ),
        ] {
            let error = read(json).expect_err(json);
            assert!(error.contains(words), "{json}: {error}");
        }
    }

    /// A string JSON cannot hold as UTF-8 is refused by the parser, never
    /// read as some neighbouring name.
    #[test]
    fn a_string_with_a_lone_surrogate_is_refused_not_replaced() {
        let error = serde_json::from_str::<Opened>(r#"{"path":"/tmp/\ud800"}"#).unwrap_err();
        assert!(error.is_syntax(), "{error}");
    }

    /// Through the saved-document path itself, which reads via a JSON value.
    #[test]
    fn a_saved_document_keeps_its_path_bytes_through_the_store() {
        let mut names = non_utf8_names();
        names.push(b"/home/someone/notes.txt".to_vec());
        for name in names {
            let document = Opened {
                path: bytes_path(&name),
            };
            let bytes = to_bytes(&document).unwrap();
            assert_eq!(from_bytes::<Opened>(&bytes).unwrap(), document);
        }
        let Err(Why::NotThisDocument(words)) =
            from_bytes::<Opened>(b"{\"schema\":1,\"path\":[47,300]}")
        else {
            panic!("a byte past 255 was read");
        };
        assert!(
            words.contains("integer `300`, expected a path byte"),
            "{words}"
        );
    }
}
