//! Whisper uses GPT-2 byte-level BPE (one printable character per byte in the tokenizer file).
//! Special tokens (transcript start, language, task, timestamps) are looked up by name in that file
//! rather than assumed.

use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
struct File {
    model: Vocabulary,
    added_tokens: Vec<Added>,
}

#[derive(Deserialize)]
struct Vocabulary {
    vocab: HashMap<String, u32>,
}

#[derive(Deserialize)]
struct Added {
    id: u32,
    content: String,
}

pub struct Tokenizer {
    pieces: Vec<Option<Vec<u8>>>,
    special: HashMap<String, u32>,
}

/// GPT-2's table from a byte to the character that spells it: the printable
/// Latin-1 bytes stand for themselves, the rest are moved above 255.
fn byte_for_character() -> HashMap<char, u8> {
    let printable = |byte: u8| matches!(byte, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
    let mut table = HashMap::with_capacity(256);
    let mut moved = 0u32;
    for byte in 0..=255u8 {
        let character = if printable(byte) {
            char::from(byte)
        } else {
            moved += 1;
            char::from_u32(255 + moved).expect("a character below U+0200")
        };
        table.insert(character, byte);
    }
    table
}

impl Tokenizer {
    /// Read a Hugging Face `tokenizer.json`.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let file: File = serde_json::from_slice(bytes)
            .map_err(|error| format!("the tokenizer file could not be read: {error}"))?;
        let table = byte_for_character();
        let most = file
            .model
            .vocab
            .values()
            .chain(file.added_tokens.iter().map(|added| &added.id))
            .copied()
            .max()
            .unwrap_or(0);
        let mut pieces = vec![None; most as usize + 1];
        for (spelling, id) in file.model.vocab {
            let bytes: Option<Vec<u8>> = spelling.chars().map(|c| table.get(&c).copied()).collect();
            pieces[id as usize] = Some(bytes.ok_or("the tokenizer spells a byte it cannot")?);
        }
        let mut special = HashMap::new();
        for added in file.added_tokens {
            pieces[added.id as usize] = None;
            special.insert(added.content, added.id);
        }
        Ok(Self { pieces, special })
    }

    pub fn special(&self, name: &str) -> Option<u32> {
        self.special.get(name).copied()
    }

    pub fn language(&self, code: &str) -> Option<u32> {
        self.special(&format!("<|{code}|>"))
    }

    pub fn languages(&self) -> Vec<u32> {
        let mut languages: Vec<u32> = self
            .special
            .iter()
            .filter(|(name, _)| {
                name.strip_prefix("<|")
                    .and_then(|rest| rest.strip_suffix("|>"))
                    .is_some_and(|code| {
                        (2..=3).contains(&code.len())
                            && code.bytes().all(|byte| byte.is_ascii_lowercase())
                    })
            })
            .map(|(_, id)| *id)
            .collect();
        languages.sort_unstable();
        languages
    }

    pub fn ordinary(&self, bytes: &[u8]) -> Option<u32> {
        self.pieces
            .iter()
            .position(|piece| piece.as_deref() == Some(bytes))
            .map(|id| id as u32)
    }

    pub fn piece(&self, id: u32) -> Option<&[u8]> {
        self.pieces.get(id as usize).and_then(Option::as_deref)
    }

    pub fn name(&self, id: u32) -> Option<&str> {
        self.special
            .iter()
            .find(|(_, held)| **held == id)
            .map(|(name, _)| name.as_str())
    }

    pub fn is_text(&self, id: u32) -> bool {
        self.pieces.get(id as usize).is_some_and(Option::is_some)
    }

    /// The text of `ids`, leaving out every special token. Bytes that do not
    /// make UTF-8 on their own — a character cut off at the end — are
    /// replaced rather than refused.
    pub fn decode(&self, ids: &[u32]) -> String {
        let bytes: Vec<u8> = ids
            .iter()
            .filter_map(|id| self.pieces.get(*id as usize).and_then(Option::as_ref))
            .flatten()
            .copied()
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tokenizer file shaped as Whisper's: `Ġ` spells the space byte and
    /// `Ã¼` spells the two bytes of ü.
    pub(crate) fn small() -> Tokenizer {
        Tokenizer::read(
            serde_json::json!({
                "model": { "type": "BPE", "vocab": {
                    "Hello": 0, "Ġworld": 1, ".": 2, "ĠGr": 3, "Ã¼": 4, "ÃŁ": 5, "e": 6,
                }},
                "added_tokens": [
                    { "id": 7, "content": "<|endoftext|>", "special": true },
                    { "id": 8, "content": "<|startoftranscript|>", "special": true },
                    { "id": 9, "content": "<|en|>", "special": true },
                    { "id": 10, "content": "<|de|>", "special": true },
                    { "id": 11, "content": "<|transcribe|>", "special": true },
                    { "id": 12, "content": "<|notimestamps|>", "special": true },
                    { "id": 13, "content": "<|0.00|>", "special": true },
                ],
            })
            .to_string()
            .as_bytes(),
        )
        .expect("a well-formed tokenizer")
    }

    #[test]
    fn tokens_decode_to_their_bytes_and_special_ones_to_nothing() {
        let tokens = small();
        assert_eq!(tokens.decode(&[8, 9, 0, 1, 2, 7]), "Hello world.");
        assert_eq!(tokens.decode(&[3, 4, 5, 6]), " Grüße");
        assert_eq!(
            tokens.decode(&[3, 4, 99]),
            " Grü",
            "unknown numbers are left out"
        );
        assert_eq!(tokens.special("<|startoftranscript|>"), Some(8));
        assert_eq!(tokens.language("de"), Some(10));
        assert_eq!(tokens.languages(), [9, 10]);
        assert!(tokens.is_text(4) && !tokens.is_text(9) && !tokens.is_text(99));
        assert_eq!(tokens.pieces.len(), 14);
        assert_eq!(tokens.ordinary(b"."), Some(2));
        assert_eq!(tokens.ordinary(b"<|en|>"), None);
    }

    #[test]
    fn the_byte_table_spells_every_byte_once() {
        let table = byte_for_character();
        assert_eq!(table.len(), 256);
        assert_eq!(table[&'Ġ'], b' ');
        assert_eq!(table[&'Ċ'], b'\n');
        assert_eq!(table[&'A'], b'A');
    }

    #[test]
    fn a_damaged_file_is_refused() {
        assert!(Tokenizer::read(b"{}").is_err());
        assert!(Tokenizer::read(b"not json").is_err());
    }
}
