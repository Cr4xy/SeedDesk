//! Pinned 8-bit quantized ONNX models on Hugging Face with fixed revision, size, and SHA-256;
//! downloaded only on demand. Whisper (MIT, onnx-community): each size has a text-only and a
//! `*_timestamped` variant exposing decoder cross-attention for word timings. wav2vec2
//! (Apache-2.0, Jonatas Grosman's `wav2vec2-large-xlsr-53-german` and `-english`): one model a
//! language, writing the letters heard ([`crate::letters`]).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Fast,
    Balanced,
    Accurate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelFile {
    /// The name it is kept under in the model's directory.
    pub name: &'static str,
    /// Its path in the published repository.
    pub path: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub directory: &'static str,
    pub repository: &'static str,
    pub revision: &'static str,
    /// The decoder's attention heads, by layer and head, that follow where
    /// in the sound each word is: none for a model that writes text alone.
    pub alignment: &'static [(usize, usize)],
    pub encoder: ModelFile,
    pub decoder: ModelFile,
    pub tokenizer: ModelFile,
}

/// Files published together, which the [`crate::store::Store`] downloads and keeps as one.
pub trait Published {
    fn directory(&self) -> &'static str;
    fn repository(&self) -> &'static str;
    fn revision(&self) -> &'static str;
    fn files(&self) -> Vec<ModelFile>;

    fn size(&self) -> u64 {
        self.files().iter().map(|file| file.size).sum()
    }

    fn address(&self, file: &ModelFile) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repository(),
            self.revision(),
            file.path
        )
    }
}

/// A language a voice can be heard in letter by letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    German,
    English,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::German, Self::English];

    /// Its code, `de` or `en`.
    pub fn code(self) -> &'static str {
        match self {
            Self::German => "de",
            Self::English => "en",
        }
    }

    pub fn of_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.code() == code)
    }
}

/// The model that writes the letters heard in one language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LetterModel {
    pub directory: &'static str,
    pub repository: &'static str,
    pub revision: &'static str,
    pub network: ModelFile,
    /// Which letter each of its answers stands for.
    pub names: ModelFile,
}

impl LetterModel {
    pub fn of(language: Language) -> Self {
        match language {
            Language::German => Self {
                directory: "letters-de",
                repository: "XDcobra/wav2vec2-large-xlsr-53-german-ONNX",
                revision: "1de8b499976baa5439b5c106cbd163d649dbe3fa",
                network: ModelFile {
                    name: "letters.onnx",
                    path: "onnx/model_int8.onnx",
                    size: 355_013_126,
                    sha256: "a74afc1e10c281c2a9689c6202bf2929edffba9ebb98b45b36be98202c4e0605",
                },
                names: ModelFile {
                    name: "vocab.json",
                    path: "vocab.json",
                    size: 429,
                    sha256: "6c8ccb57b9bdd9cd6ba17fe4d872f315dabb7356015774eabf155847219f1cee",
                },
            },
            Language::English => Self {
                directory: "letters-en",
                repository: "Xenova/wav2vec2-large-xlsr-53-english",
                revision: "1069a135be5e7a72b173421acc29111b0763adf8",
                network: ModelFile {
                    name: "letters.onnx",
                    path: "onnx/model_quantized.onnx",
                    size: 317_490_718,
                    sha256: "86b7d6b8603fd4dec80d92edae4bc71ebab57ef4dd671883ffe20c13eb95444c",
                },
                names: ModelFile {
                    name: "vocab.json",
                    path: "vocab.json",
                    size: 369,
                    sha256: "f7a204596a4f25139bf3e0e3f6d5d205f16cd58fb6aa29e29bb70240a60401e4",
                },
            },
        }
    }
}

impl Published for LetterModel {
    fn directory(&self) -> &'static str {
        self.directory
    }

    fn repository(&self) -> &'static str {
        self.repository
    }

    fn revision(&self) -> &'static str {
        self.revision
    }

    fn files(&self) -> Vec<ModelFile> {
        vec![self.names, self.network]
    }
}

/// The tokenizer is the same file for every multilingual Whisper.
const TOKENIZER: ModelFile = ModelFile {
    name: "tokenizer.json",
    path: "tokenizer.json",
    size: 2_480_466,
    sha256: "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
};

impl Model {
    /// The model of `size` that writes text alone.
    pub fn of(size: Size) -> Self {
        match size {
            Size::Fast => Self {
                directory: "whisper-tiny",
                repository: "onnx-community/whisper-tiny",
                revision: "ff4177021cc41f7db950912b73ea4fdf7d01d8e7",
                alignment: &[],
                encoder: ModelFile {
                    name: "encoder.onnx",
                    path: "onnx/encoder_model_quantized.onnx",
                    size: 10_124_990,
                    sha256: "2af4a414ca47aa30f61246017e5fe82b0a8d229281d1255ba666a2a7f6b84d19",
                },
                decoder: ModelFile {
                    name: "decoder.onnx",
                    path: "onnx/decoder_model_merged_quantized.onnx",
                    size: 30_719_241,
                    sha256: "25e807a962b6349356d0ea5d0dfe530b7e5bf0e2a484aeca0359d03143faddd3",
                },
                tokenizer: TOKENIZER,
            },
            Size::Balanced => Self {
                directory: "whisper-base",
                repository: "onnx-community/whisper-base",
                revision: "1846881b6b3a3024392c1eea3ad983695bc23925",
                alignment: &[],
                encoder: ModelFile {
                    name: "encoder.onnx",
                    path: "onnx/encoder_model_quantized.onnx",
                    size: 23_201_314,
                    sha256: "5862993336bf33acd23736071aae2b32261d3b1b2f37780194460d4ef974dd46",
                },
                decoder: ModelFile {
                    name: "decoder.onnx",
                    path: "onnx/decoder_model_merged_quantized.onnx",
                    size: 53_693_315,
                    sha256: "fa3ef9902734ce5ae6f9ef2bdb2ba9a6c4b5785b09f4f420ce036573dc9d090b",
                },
                tokenizer: TOKENIZER,
            },
            Size::Accurate => Self {
                directory: "whisper-small",
                repository: "onnx-community/whisper-small",
                revision: "36050c46d777d46dc4b5f43f6d90574fc38f8732",
                alignment: &[],
                encoder: ModelFile {
                    name: "encoder.onnx",
                    path: "onnx/encoder_model_quantized.onnx",
                    size: 92_326_160,
                    sha256: "a43a83f3c5361cd591cfa7c36f14b43cf7cb22f47a415cc14a8d557be800fa92",
                },
                decoder: ModelFile {
                    name: "decoder.onnx",
                    path: "onnx/decoder_model_merged_quantized.onnx",
                    size: 156_750_845,
                    sha256: "ec07c3cbb64172c39791e26ee870a65ac22b458c36722bfe2776b3dbf741e0c9",
                },
                tokenizer: TOKENIZER,
            },
        }
    }

    /// Fast falls back to base because tiny places words too loosely for alignment.
    pub fn timed(size: Size) -> Self {
        match size {
            Size::Fast | Size::Balanced => Self {
                directory: "whisper-base-timed",
                repository: "onnx-community/whisper-base_timestamped",
                revision: "608c49e61301901684bc36cac8f74b95ff6b5a8e",
                alignment: &[
                    (3, 1),
                    (4, 2),
                    (4, 3),
                    (4, 7),
                    (5, 1),
                    (5, 2),
                    (5, 4),
                    (5, 6),
                ],
                encoder: ModelFile {
                    name: "encoder.onnx",
                    path: "onnx/encoder_model_quantized.onnx",
                    size: 23_159_167,
                    sha256: "2714484ebe1bae7c1646e8eadb768bb9d415cf11763466d21f23039a29c62e6f",
                },
                decoder: ModelFile {
                    name: "decoder.onnx",
                    path: "onnx/decoder_model_merged_quantized.onnx",
                    size: 53_712_708,
                    sha256: "cf9a8d5bcddc0917a0078135b484cedcaf44f28909cd91910abd29dced9171db",
                },
                tokenizer: TOKENIZER,
            },
            Size::Accurate => Self {
                directory: "whisper-small-timed",
                repository: "onnx-community/whisper-small_timestamped",
                revision: "65caa70f294b46e1c33ff820aae6b16d048ab818",
                alignment: &[
                    (5, 3),
                    (5, 9),
                    (8, 0),
                    (8, 4),
                    (8, 7),
                    (8, 8),
                    (9, 0),
                    (9, 7),
                    (9, 9),
                    (10, 5),
                ],
                encoder: ModelFile {
                    name: "encoder.onnx",
                    path: "onnx/encoder_model_quantized.onnx",
                    size: 92_240_498,
                    sha256: "9f5635b596e6084045c7426ca6f6f99db8ce606ea895397c3b4a3c0aa3f9b070",
                },
                decoder: ModelFile {
                    name: "decoder.onnx",
                    path: "onnx/decoder_model_merged_quantized.onnx",
                    size: 156_795_750,
                    sha256: "c831996a6d5a535cf17447b0d7ecc36da6b72696e6fb906852ba6136b9199abb",
                },
                tokenizer: TOKENIZER,
            },
        }
    }
}

impl Model {
    pub fn files(&self) -> [ModelFile; 3] {
        [self.tokenizer, self.encoder, self.decoder]
    }

    pub fn size(&self) -> u64 {
        Published::size(self)
    }

    pub fn address(&self, file: &ModelFile) -> String {
        Published::address(self, file)
    }
}

impl Published for Model {
    fn directory(&self) -> &'static str {
        self.directory
    }

    fn repository(&self) -> &'static str {
        self.repository
    }

    fn revision(&self) -> &'static str {
        self.revision
    }

    fn files(&self) -> Vec<ModelFile> {
        self.files().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_is_pinned_and_sized_as_settings_says() {
        for (choice, megabytes) in [
            (Size::Fast, 43),
            (Size::Balanced, 79),
            (Size::Accurate, 252),
        ] {
            let model = Model::of(choice);
            assert_eq!(model.revision.len(), 40);
            for file in model.files() {
                assert_eq!(file.sha256.len(), 64);
                assert!(file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
                assert!(model
                    .address(&file)
                    .starts_with("https://huggingface.co/onnx-community/whisper-"));
                assert!(model.address(&file).contains(model.revision));
            }
            assert_eq!((model.size() + 500_000) / 1_000_000, megabytes);
            assert!(model.alignment.is_empty());
            let timed = Model::timed(choice);
            assert!(!timed.alignment.is_empty());
            assert!(timed.repository.ends_with("_timestamped"));
            for file in timed.files() {
                assert_eq!(file.sha256.len(), 64);
            }
        }
    }

    #[test]
    fn every_letter_model_is_pinned_and_known_by_its_language() {
        for language in Language::ALL {
            assert_eq!(Language::of_code(language.code()), Some(language));
            let model = LetterModel::of(language);
            assert_eq!(model.revision.len(), 40);
            assert!(model.directory.ends_with(language.code()));
            for file in model.files() {
                assert_eq!(file.sha256.len(), 64);
                assert!(file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
                assert!(model.address(&file).contains(model.revision));
            }
        }
        assert_eq!(Language::of_code("fr"), None);
    }
}
