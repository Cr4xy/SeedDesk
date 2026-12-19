//! File representation is retained independently of the editor's normalized text.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileText {
    pub text: String,
    pub encoding: Encoding,
}
impl From<String> for FileText {
    fn from(text: String) -> Self {
        Self {
            text,
            encoding: Encoding::Utf8,
        }
    }
}
impl From<&str> for FileText {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
impl std::ops::Deref for FileText {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}
impl PartialEq<FileText> for String {
    fn eq(&self, other: &FileText) -> bool {
        self == &other.text
    }
}
impl PartialEq<&str> for FileText {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}
impl PartialEq<String> for FileText {
    fn eq(&self, other: &String) -> bool {
        &self.text == other
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotText,
    NeedsMemory(seeddesk_app_storage::memory::Shortfall),
}

impl FileText {
    /// Decodes file bytes per BOM; pre-counts UTF-16's UTF-8 length, admits against free memory,
    /// and reserves once so text never reallocates while bytes are held.
    /// Returns NotText for invalid bytes or NeedsMemory if decoded UTF-16 exceeds free memory.
    pub fn decode(mut bytes: Vec<u8>) -> Result<Self, Refusal> {
        let (encoding, skip) = if bytes.starts_with(&[0xff, 0xfe]) {
            (Encoding::Utf16Le, 2)
        } else if bytes.starts_with(&[0xfe, 0xff]) {
            (Encoding::Utf16Be, 2)
        } else if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            (Encoding::Utf8Bom, 3)
        } else {
            (Encoding::Utf8, 0)
        };
        let text = match encoding {
            Encoding::Utf8 => String::from_utf8(bytes).map_err(|_| Refusal::NotText)?,
            Encoding::Utf8Bom => {
                bytes.drain(..skip);
                String::from_utf8(bytes).map_err(|_| Refusal::NotText)?
            }
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let payload = &bytes[skip..];
                if payload.len() % 2 != 0 {
                    return Err(Refusal::NotText);
                }
                let units = || {
                    payload.chunks_exact(2).map(|pair| {
                        let pair = [pair[0], pair[1]];
                        if encoding == Encoding::Utf16Le {
                            u16::from_le_bytes(pair)
                        } else {
                            u16::from_be_bytes(pair)
                        }
                    })
                };
                let mut length = 0_usize;
                for character in char::decode_utf16(units()) {
                    length += character.map_err(|_| Refusal::NotText)?.len_utf8();
                }
                let needed = length as u64;
                seeddesk_app_storage::memory::require_stated(needed);
                seeddesk_app_storage::memory::admit(None, needed).map_err(Refusal::NeedsMemory)?;
                let mut text = String::new();
                text.try_reserve_exact(length).map_err(|_| {
                    Refusal::NeedsMemory(seeddesk_app_storage::memory::Shortfall {
                        size: None,
                        needed,
                        free: None,
                    })
                })?;
                // Every unit was checked above.
                text.extend(char::decode_utf16(units()).flatten());
                text
            }
        };
        Ok(Self { text, encoding })
    }
    pub fn document(&self) -> crate::document::Document {
        let mut document = crate::document::Document::from_file_text(&self.text);
        document.set_encoding(self.encoding);
        document
    }
}
impl Encoding {
    pub fn encode(self, text: &str) -> std::borrow::Cow<'_, [u8]> {
        match self {
            Self::Utf8 => std::borrow::Cow::Borrowed(text.as_bytes()),
            Self::Utf8Bom => {
                std::borrow::Cow::Owned([b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat())
            }
            Self::Utf16Le | Self::Utf16Be => {
                let mut bytes = Vec::new();
                bytes.extend_from_slice(if self == Self::Utf16Le {
                    &[0xff, 0xfe]
                } else {
                    &[0xfe, 0xff]
                });
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&if self == Self::Utf16Le {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    });
                }
                std::borrow::Cow::Owned(bytes)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_bom_representation_round_trips_exactly() {
        for encoding in [
            Encoding::Utf8,
            Encoding::Utf8Bom,
            Encoding::Utf16Le,
            Encoding::Utf16Be,
        ] {
            let text = "Hello\r\nλ🙂\r\n";
            let bytes = encoding.encode(text).into_owned();
            let decoded = FileText::decode(bytes.clone()).unwrap();
            assert_eq!(decoded.text, text);
            assert_eq!(decoded.encoding, encoding);
            let document = decoded.document();
            assert_eq!(
                document.encoding().encode(&document.file_text()).as_ref(),
                bytes.as_slice()
            );
        }
    }
    #[test]
    fn utf16_text_past_the_free_memory_is_refused_before_it_is_decoded() {
        // 3 Mi units of one CJK character: 6 MiB of UTF-16, 9 MiB of text.
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(std::iter::repeat_n([0x2d, 0x4e], 3 << 20).flatten());
        seeddesk_app_storage::memory::with_free(Some(4 << 20), || {
            assert_eq!(
                FileText::decode(bytes),
                Err(Refusal::NeedsMemory(
                    seeddesk_app_storage::memory::Shortfall {
                        size: None,
                        needed: 9 << 20,
                        free: Some(4 << 20),
                    }
                ))
            );
        });
    }
    #[test]
    fn malformed_utf16_and_utf8_are_refused() {
        for bytes in [
            vec![0xff, 0xfe, 0],
            vec![0xff, 0xfe, 0, 0xd8],
            vec![0xfe, 0xff, 0xdc, 0],
            vec![0x80],
        ] {
            assert!(FileText::decode(bytes).is_err());
        }
    }
}
