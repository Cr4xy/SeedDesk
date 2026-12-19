//! Runs Whisper on RTen using a merged decoder (`use_cache_branch` selects initial vs cached step)
//! with greedy text-only decoding (no timestamps or translation, only ordinary tokens or EOS).
//! Timestamped models expose cross-attention for `Whisper::words` (`crate::align`).

use crate::align::{self, Word};
use crate::mel;
use crate::tokens::Tokenizer;
use rten::{Dimension, Model, NodeId, Value, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::Tensor;
use std::path::Path;

/// The most tokens one thirty-second window may write. Whisper's own limit
/// is 448 including the prompt; speech that fast does not exist.
const MOST_TOKENS: usize = 220;

struct Decoder {
    model: Model,
    input_ids: NodeId,
    hidden: NodeId,
    use_cache: NodeId,
    /// `past_key_values.N.{decoder,encoder}.{key,value}`, layer by layer.
    past: Vec<NodeId>,
    logits: NodeId,
    /// `present.N...`, in the same order as `past`.
    present: Vec<NodeId>,
    /// `cross_attentions.N`, layer by layer, when the model answers them.
    attention: Vec<NodeId>,
    heads: usize,
    head_size: usize,
}

const CACHES: [&str; 4] = [
    "decoder.key",
    "decoder.value",
    "encoder.key",
    "encoder.value",
];

fn node(model: &Model, name: &str) -> Result<NodeId, String> {
    model
        .find_node(name)
        .ok_or_else(|| format!("the model has no {name}"))
}

fn fixed(dimension: Option<&Dimension>) -> Option<usize> {
    match dimension {
        Some(Dimension::Fixed(size)) => Some(*size),
        _ => None,
    }
}

impl Decoder {
    fn new(model: Model) -> Result<Self, String> {
        let layers = model
            .input_ids()
            .iter()
            .filter_map(|id| model.node_info(*id)?.name())
            .filter(|name| name.starts_with("past_key_values."))
            .count()
            / CACHES.len();
        if layers == 0 {
            return Err("the decoder keeps no attention cache".into());
        }
        let mut past = Vec::new();
        let mut present = Vec::new();
        for layer in 0..layers {
            for cache in CACHES {
                past.push(node(&model, &format!("past_key_values.{layer}.{cache}"))?);
                present.push(node(&model, &format!("present.{layer}.{cache}"))?);
            }
        }
        let shape = model
            .node_info(past[0])
            .and_then(|info| info.shape())
            .ok_or("the decoder does not say how its cache is shaped")?;
        let (heads, head_size) = match (fixed(shape.get(1)), fixed(shape.get(3))) {
            (Some(heads), Some(size)) if shape.len() == 4 => (heads, size),
            _ => return Err("the decoder's cache is not shaped as Whisper's".into()),
        };
        Ok(Self {
            input_ids: node(&model, "input_ids")?,
            hidden: node(&model, "encoder_hidden_states")?,
            use_cache: node(&model, "use_cache_branch")?,
            logits: node(&model, "logits")?,
            attention: (0..layers)
                .map_while(|layer| model.find_node(&format!("cross_attentions.{layer}")))
                .collect(),
            past,
            present,
            heads,
            head_size,
            model,
        })
    }

    fn step(
        &self,
        ids: &[u32],
        hidden: &Value,
        past: Option<&[Value]>,
    ) -> Result<(Vec<f32>, Vec<Value>), String> {
        let ids: Vec<i32> = ids.iter().map(|id| *id as i32).collect();
        let length = ids.len();
        let mut inputs: Vec<(NodeId, ValueOrView)> = vec![
            (self.input_ids, Tensor::from_data(&[1, length], ids).into()),
            (self.hidden, hidden.into()),
            (
                self.use_cache,
                Tensor::from_data(&[1], vec![i32::from(past.is_some())]).into(),
            ),
        ];
        for (at, id) in self.past.iter().enumerate() {
            let value: ValueOrView = match past {
                Some(past) => (&past[at]).into(),
                None => Tensor::<f32>::zeros(&[1, self.heads, 0, self.head_size]).into(),
            };
            inputs.push((*id, value));
        }
        let wanted: Vec<NodeId> = std::iter::once(self.logits)
            .chain(self.present.iter().copied())
            .collect();
        let mut outputs = self
            .model
            .run(inputs, &wanted, None)
            .map_err(|error| format!("the decoder failed: {error}"))?;
        let logits: Tensor<f32> = outputs
            .remove(0)
            .try_into()
            .map_err(|_| "the decoder's scores are not numbers".to_owned())?;
        let shape = logits.shape().to_vec();
        if shape.len() != 3 || shape[1] != length {
            return Err("the decoder's scores are not shaped as asked".into());
        }
        let last = logits.slice((0, length - 1)).to_vec();
        Ok((last, outputs))
    }

    /// Where heads `heads` of the decoder listened while reading `ids`
    /// through once: for each token, the attention each moment of the sound
    /// had, the heads averaged after each is evened out.
    fn listened(
        &self,
        ids: &[u32],
        hidden: &Value,
        heads: &[(usize, usize)],
        moments: usize,
    ) -> Result<Vec<Vec<f32>>, String> {
        let layers: Vec<usize> = {
            let mut layers: Vec<usize> = heads.iter().map(|(layer, _)| *layer).collect();
            layers.sort_unstable();
            layers.dedup();
            layers
        };
        if layers.iter().any(|layer| *layer >= self.attention.len()) {
            return Err("the decoder does not say where it listened".into());
        }
        let length = ids.len();
        let ids: Vec<i32> = ids.iter().map(|id| *id as i32).collect();
        let mut inputs: Vec<(NodeId, ValueOrView)> = vec![
            (self.input_ids, Tensor::from_data(&[1, length], ids).into()),
            (self.hidden, hidden.into()),
            (self.use_cache, Tensor::from_data(&[1], vec![0i32]).into()),
        ];
        for id in &self.past {
            inputs.push((
                *id,
                Tensor::<f32>::zeros(&[1, self.heads, 0, self.head_size]).into(),
            ));
        }
        let wanted: Vec<NodeId> = layers.iter().map(|layer| self.attention[*layer]).collect();
        let outputs = self
            .model
            .run(inputs, &wanted, None)
            .map_err(|error| format!("the decoder failed: {error}"))?;
        let mut sum = vec![vec![0f32; moments]; length];
        for (layer, output) in layers.iter().zip(outputs) {
            let weights: Tensor<f32> = output
                .try_into()
                .map_err(|_| "the decoder's attention is not numbers".to_owned())?;
            let shape = weights.shape().to_vec();
            if shape.len() != 4 || shape[2] != length || shape[3] < moments {
                return Err("the decoder's attention is not shaped as asked".into());
            }
            for (_, head) in heads.iter().filter(|(held, _)| held == layer) {
                if *head >= shape[1] {
                    return Err("the model names a head its decoder has not".into());
                }
                let rows: Vec<Vec<f32>> = (0..length)
                    .map(|token| {
                        (0..moments)
                            .map(|moment| weights[[0, *head, token, moment]])
                            .collect()
                    })
                    .collect();
                for (total, row) in sum.iter_mut().zip(align::evened(&rows)) {
                    for (into, value) in total.iter_mut().zip(row) {
                        *into += value / heads.len() as f32;
                    }
                }
            }
        }
        Ok(sum)
    }
}

pub struct Whisper {
    encoder: Model,
    decoder: Decoder,
    tokens: Tokenizer,
    start: u32,
    end: u32,
    transcribe: u32,
    no_timestamps: u32,
    /// A lone space, which never starts a text.
    space: Option<u32>,
    alignment: &'static [(usize, usize)],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// The model's code for it, `de` or `en`.
    pub language: String,
    pub words: Vec<Word>,
}

/// Below this level a stretch is silence: the model is not asked, because
/// it is known to invent words for silence.
const SILENCE: f32 = 0.003;

fn best(scores: &[f32], allowed: impl Fn(u32) -> bool) -> Option<u32> {
    scores
        .iter()
        .enumerate()
        .filter(|(id, _)| allowed(*id as u32))
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(id, _)| id as u32)
}

impl Whisper {
    pub fn open(encoder: &Path, decoder: &Path, tokenizer: &Path) -> Result<Self, String> {
        let tokens = Tokenizer::read(
            &std::fs::read(tokenizer)
                .map_err(|error| format!("the tokenizer could not be read: {error}"))?,
        )?;
        let special = |name: &str| {
            tokens
                .special(name)
                .ok_or_else(|| format!("the tokenizer has no {name}"))
        };
        let start = special("<|startoftranscript|>")?;
        let end = special("<|endoftext|>")?;
        let transcribe = special("<|transcribe|>")?;
        let no_timestamps = special("<|notimestamps|>")?;
        let space = tokens.ordinary(b" ");
        let encoder = Model::load_file(encoder)
            .map_err(|error| format!("the encoder could not be opened: {error}"))?;
        let decoder = Decoder::new(
            Model::load_file(decoder)
                .map_err(|error| format!("the decoder could not be opened: {error}"))?,
        )?;
        Ok(Self {
            encoder,
            decoder,
            tokens,
            start,
            end,
            transcribe,
            no_timestamps,
            space,
            alignment: &[],
        })
    }

    /// The same model, putting times on words through `heads`
    /// ([`crate::models::Model::alignment`]).
    #[must_use]
    pub fn aligned(mut self, heads: &'static [(usize, usize)]) -> Self {
        self.alignment = heads;
        self
    }

    fn hear(&self, samples: &[f32]) -> Result<Value, String> {
        let features = Tensor::from_data(&[1, mel::BANDS, mel::FRAMES], mel::spectrogram(samples));
        self.encoder
            .run_one(features.into(), None)
            .map_err(|error| format!("the encoder failed: {error}"))
    }

    fn language_of(&self, hidden: &Value, language: &str) -> Result<u32, String> {
        Ok(match self.tokens.language(language) {
            Some(token) => token,
            None => {
                let (scores, _) = self.decoder.step(&[self.start], &hidden, None)?;
                let languages = self.tokens.languages();
                best(&scores, |id| languages.binary_search(&id).is_ok())
                    .ok_or("the model names no language")?
            }
        })
    }

    fn written(&self, hidden: &Value, prompt: &[u32; 4]) -> Result<Vec<u32>, String> {
        let hidden = hidden.clone();
        let hidden = &hidden;
        let (mut scores, mut cache) = self.decoder.step(prompt, hidden, None)?;
        // The cross-attention half of the cache is the encoder's and stays
        // as the first step made it.
        let crossing: Vec<bool> = (0..cache.len())
            .map(|at| CACHES[at % CACHES.len()].starts_with("encoder"))
            .collect();
        let mut written = Vec::new();
        for _ in 0..MOST_TOKENS {
            let first = written.is_empty();
            let Some(next) = best(&scores, |id| {
                (id == self.end && !first)
                    || (self.tokens.is_text(id) && !(first && Some(id) == self.space))
            }) else {
                break;
            };
            if next == self.end {
                break;
            }
            written.push(next);
            let (following, present) = self.decoder.step(&[next], hidden, Some(&cache))?;
            scores = following;
            for (at, value) in present.into_iter().enumerate() {
                if !crossing[at] {
                    cache[at] = value;
                }
            }
        }
        Ok(written)
    }

    fn window(&self, samples: &[f32], language: &str) -> Result<String, String> {
        let hidden = self.hear(samples)?;
        let language = self.language_of(&hidden, language)?;
        let prompt = [self.start, language, self.transcribe, self.no_timestamps];
        Ok(self.tokens.decode(&self.written(&hidden, &prompt)?))
    }

    /// The text of 16 kHz mono `samples`, in `language`, a model language
    /// code, or `auto`.
    pub fn transcribe(&self, samples: &[f32], language: &str) -> Result<String, String> {
        let mut text = String::new();
        for window in samples.chunks(mel::WINDOW_SAMPLES) {
            text.push_str(&self.window(window, language)?);
        }
        Ok(text)
    }

    /// Transcribes 16 kHz mono samples (`language` code or `"auto"`, locked from first speech) in
    /// 30s windows, rewinding to the last word at full-window boundaries so words are not split;
    /// requires `Self::aligned`. `going` receives samples heard before each window and returns
    /// false to stop.
    pub fn words(
        &self,
        samples: &[f32],
        language: &str,
        going: &mut dyn FnMut(usize) -> bool,
    ) -> Result<Heard, String> {
        if self.alignment.is_empty() {
            return Err("this model writes text alone, without times".into());
        }
        let mut found = Vec::new();
        let mut chosen: Option<u32> = self.tokens.language(language);
        let mut offset = 0;
        while offset < samples.len() {
            if !going(offset) {
                return Err("stopped".into());
            }
            let end = (offset + mel::WINDOW_SAMPLES).min(samples.len());
            let window = &samples[offset..end];
            let loudest = window
                .iter()
                .fold(0f32, |most, sample| most.max(sample.abs()));
            if loudest < SILENCE {
                offset = end;
                continue;
            }
            let hidden = self.hear(window)?;
            let language = match chosen {
                Some(token) => token,
                None => {
                    let token = self.language_of(&hidden, "auto")?;
                    chosen = Some(token);
                    token
                }
            };
            let prompt = [self.start, language, self.transcribe, self.no_timestamps];
            let written = self.written(&hidden, &prompt)?;
            let seconds = offset as f64 / crate::audio::RATE as f64;
            let moments = (window.len() / mel::HOP / 2).clamp(1, mel::FRAMES / 2);
            let mut heard = self.timed(&hidden, &prompt, &written, moments, seconds)?;
            align::fitted(&mut heard, window, seconds);
            let full = end - offset == mel::WINDOW_SAMPLES && end < samples.len();
            let next = match heard.last() {
                Some(last) if full && heard.len() > 1 => {
                    let from = ((last.start - seconds) * crate::audio::RATE as f64) as usize;
                    if from > mel::WINDOW_SAMPLES / 6 {
                        heard.pop();
                        offset + from
                    } else {
                        end
                    }
                }
                _ => end,
            };
            found.extend(heard);
            offset = next;
        }
        let language = chosen
            .and_then(|token| self.tokens.name(token))
            .and_then(|name| name.strip_prefix("<|")?.strip_suffix("|>"))
            .unwrap_or("")
            .to_owned();
        Ok(Heard {
            language,
            words: found,
        })
    }

    fn timed(
        &self,
        hidden: &Value,
        prompt: &[u32; 4],
        written: &[u32],
        moments: usize,
        seconds: f64,
    ) -> Result<Vec<Word>, String> {
        if written.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<u32> = prompt
            .iter()
            .chain(written)
            .chain(std::iter::once(&self.end))
            .copied()
            .collect();
        let listened = self
            .decoder
            .listened(&ids, hidden, self.alignment, moments)?;
        // Token i is predicted at row i - 1, so slice from the last prompt token to the token
        // before EOT.
        let rows = &listened[prompt.len() - 1..ids.len() - 1];
        let begins = align::path(rows);
        let pieces: Vec<Vec<u8>> = written
            .iter()
            .map(|id| self.tokens.piece(*id).unwrap_or_default().to_vec())
            .collect();
        let starts = &begins[..written.len()];
        let end = begins[written.len()];
        Ok(align::words(&pieces, starts, end, seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_admitted_tokens_are_chosen() {
        let scores = [0.1, 5.0, 0.3, 9.0];
        assert_eq!(best(&scores, |_| true), Some(3));
        assert_eq!(best(&scores, |id| id != 3), Some(1));
        assert_eq!(best(&scores, |id| id == 0 || id == 2), Some(2));
        assert_eq!(best(&scores, |_| false), None);
    }
}
