//! Hears a recording letter by letter, for cutting a voice.
//!
//! [`crate::whisper`] writes what somebody meant to say: it leaves out a word begun twice, a
//! stutter and half a word, and places words a tenth of a second off. A cut needs what was said.
//! The wav2vec2 models here answer, for every 20 ms of sound, the letter heard there or none
//! (connectionist temporal classification), with no idea of what a sentence should say. Their
//! spelling is rough ("nochmal" as "noch mal"), so their words are evidence of sound, never text
//! to show.

use crate::audio::RATE;
use rten::{Model, NodeId};
use rten_tensor::prelude::*;
use rten_tensor::Tensor;
use std::collections::HashMap;
use std::path::Path;

/// How many samples of the 16 kHz sound one answer of the model covers.
const STEP: usize = 320;
/// One answer's length in seconds.
pub const STEP_SECONDS: f64 = STEP as f64 / RATE as f64;
/// What is read at once, and what is heard on each side of it only so that no letter stands at
/// the edge of what the model hears.
const WINDOW: usize = 24 * RATE;
const AROUND: usize = 2 * RATE;
/// The fewest samples the model's first layers can read.
const LEAST: usize = 400;
/// Silence inside a word this long, in seconds, ends the word, whether or not the model writes a
/// gap there.
const PAUSE: f64 = 0.28;

/// Levels are read this often, in seconds.
pub const LEVEL_SECONDS: f64 = 0.01;

/// What the model wrote for one step of the sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// The gap between two words.
    Gap,
    Letter(char),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Letter {
    pub letter: char,
    /// When it is heard, in seconds.
    pub at: f64,
}

/// One word as it sounded.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// Its letters, never none.
    pub letters: Vec<Letter>,
    /// When it begins and stops being audible: from its letters outwards for as long as it
    /// sounds ([`audible`]).
    pub start: f64,
    pub end: f64,
}

impl Word {
    pub fn text(&self) -> String {
        self.letters.iter().map(|letter| letter.letter).collect()
    }

    /// When its first letter is heard, and when its last is over.
    pub fn letters_span(&self) -> (f64, f64) {
        let first = self.letters.first().map_or(self.start, |letter| letter.at);
        let last = self.letters.last().map_or(self.end, |letter| letter.at);
        (first, last + STEP_SECONDS)
    }
}

/// The model of one language, opened.
pub struct Letters {
    model: Model,
    input: NodeId,
    output: NodeId,
    written: Vec<Step>,
}

/// What each of the model's answers stands for, from its `vocab.json`.
fn vocabulary(json: &[u8]) -> Result<Vec<Step>, String> {
    let ids: HashMap<String, usize> = serde_json::from_slice(json)
        .map_err(|error| format!("the letters' names could not be read: {error}"))?;
    let mut out = vec![Step::Nothing; ids.len()];
    for (name, id) in ids {
        let slot = out
            .get_mut(id)
            .ok_or("the letters' names are numbered with gaps")?;
        let mut letters = name.chars();
        *slot = match (letters.next(), letters.next()) {
            (Some('|'), None) => Step::Gap,
            (Some(letter), None) => Step::Letter(letter),
            // `<pad>` and the other marks.
            _ => Step::Nothing,
        };
    }
    Ok(out)
}

/// The samples as the model was taught them: around zero, with the same spread however loud the
/// recording is.
fn evened(samples: &[f32]) -> Vec<f32> {
    let count = samples.len().max(1) as f64;
    let mean = samples.iter().map(|s| f64::from(*s)).sum::<f64>() / count;
    let variance = samples
        .iter()
        .map(|s| (f64::from(*s) - mean).powi(2))
        .sum::<f64>()
        / count;
    let spread = (variance + 1e-7).sqrt();
    samples
        .iter()
        .map(|s| ((f64::from(*s) - mean) / spread) as f32)
        .collect()
}

impl Letters {
    /// # Errors
    /// Why the model or the names of its letters could not be read.
    pub fn open(model: &Path, names: &Path) -> Result<Self, String> {
        let written = vocabulary(
            &std::fs::read(names)
                .map_err(|error| format!("the letters' names could not be read: {error}"))?,
        )?;
        let model = Model::load_file(model)
            .map_err(|error| format!("the letter model could not be opened: {error}"))?;
        let node = |name: &str| {
            model
                .find_node(name)
                .ok_or_else(|| format!("the letter model has no {name}"))
        };
        Ok(Self {
            input: node("input_values")?,
            output: node("logits")?,
            written,
            model,
        })
    }

    /// What is heard in each step of `samples`, 16 kHz mono sound read as a whole by the model.
    fn window(&self, samples: &[f32]) -> Result<Vec<Step>, String> {
        let mut samples = evened(samples);
        if samples.len() < LEAST {
            samples.resize(LEAST, 0.0);
        }
        let input = Tensor::from_data(&[1, samples.len()], samples);
        let scores: Tensor<f32> = self
            .model
            .run(vec![(self.input, input.into())], &[self.output], None)
            .map_err(|error| format!("the letter model failed: {error}"))?
            .remove(0)
            .try_into()
            .map_err(|_| "the letter model's scores are not numbers".to_owned())?;
        let shape = scores.shape().to_vec();
        if shape.len() != 3 || shape[2] != self.written.len() {
            return Err("the letter model's scores are not shaped as its letters".into());
        }
        Ok((0..shape[1])
            .map(|step| {
                (0..shape[2])
                    .max_by(|a, b| scores[[0, step, *a]].total_cmp(&scores[[0, step, *b]]))
                    .map_or(Step::Nothing, |best| self.written[best])
            })
            .collect())
    }

    /// What is heard in each [`STEP_SECONDS`] of `samples`, 16 kHz mono sound. `going` hears how
    /// many samples have been read, now and then, and answers whether to go on.
    ///
    /// # Errors
    /// Why the model could not read the sound, or that it was stopped.
    pub fn steps(
        &self,
        samples: &[f32],
        going: &mut dyn FnMut(usize) -> bool,
    ) -> Result<Vec<Step>, String> {
        windowed(samples, going, &mut |window| self.window(window))
    }
}

/// `samples` read by `read` a window at a time, each with a little of the sound around it that is
/// heard and left out again.
fn windowed(
    samples: &[f32],
    going: &mut dyn FnMut(usize) -> bool,
    read: &mut dyn FnMut(&[f32]) -> Result<Vec<Step>, String>,
) -> Result<Vec<Step>, String> {
    let mut out = Vec::with_capacity(samples.len() / STEP + 1);
    for start in (0..samples.len()).step_by(WINDOW) {
        if !going(start) {
            return Err("stopped".into());
        }
        let from = start.saturating_sub(AROUND);
        let stop = (start + WINDOW).min(samples.len());
        let to = (start + WINDOW + AROUND).min(samples.len());
        let steps = read(&samples[from..to])?;
        let wanted = (stop - start).div_ceil(STEP);
        let heard = steps.into_iter().skip((start - from) / STEP).take(wanted);
        out.extend(heard);
        // The model answers a step or so less than the sound's end has.
        out.resize((start / STEP) + wanted, Step::Nothing);
    }
    Ok(out)
}

/// How loud `samples`, 16 kHz mono, are in each [`LEVEL_SECONDS`], in decibels below full scale.
pub fn levels(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(RATE / 100)
        .map(|chunk| {
            let power = chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32;
            10.0 * (power + 1e-12).log10()
        })
        .collect()
}

/// The level, in decibels below full scale, under which nothing of a voice is heard in a recording
/// whose [`levels`] these are: well under its loudest speech, and over the noise of its room.
pub fn quiet(levels: &[f32]) -> f32 {
    const UNDER_SPEECH: f32 = 28.0;
    const OVER_NOISE: f32 = 8.0;
    /// In a noisy room the line stays this far under the speech, or half of it would be noise.
    const AT_LEAST_UNDER: f32 = 12.0;
    /// Under this nothing is ever heard: a recording that holds no speech at all is silence.
    const SILENCE: f32 = -75.0;
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let at = |hundredth: usize| {
        sorted
            .get(sorted.len() * hundredth / 100)
            .copied()
            .unwrap_or(-90.0)
    };
    let speech = at(99);
    (speech - UNDER_SPEECH)
        .max(at(10) + OVER_NOISE)
        .min(speech - AT_LEAST_UNDER)
        .max(SILENCE)
}

/// The words of `steps`, their edges set by how loud the sound is in `levels`.
pub fn words(steps: &[Step], levels: &[f32]) -> Vec<Word> {
    let mut out: Vec<Vec<Letter>> = Vec::new();
    let mut word: Vec<Letter> = Vec::new();
    let mut before = Step::Nothing;
    let mut last = 0.0;
    for (index, step) in steps.iter().enumerate() {
        let at = index as f64 * STEP_SECONDS;
        match *step {
            Step::Gap => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            Step::Letter(letter) => {
                // A letter held over several steps is one letter.
                if *step != before {
                    if !word.is_empty() && at - last > PAUSE {
                        out.push(std::mem::take(&mut word));
                    }
                    word.push(Letter { letter, at });
                }
                last = at;
            }
            Step::Nothing => {}
        }
        before = *step;
    }
    if !word.is_empty() {
        out.push(word);
    }
    let mut out: Vec<Word> = out
        .into_iter()
        .map(|letters| {
            let mut word = Word {
                letters,
                start: 0.0,
                end: 0.0,
            };
            (word.start, word.end) = word.letters_span();
            word
        })
        .collect();
    audible(&mut out, levels);
    out
}

/// Widens each word from its letters to where it is no longer heard: its first sound may begin a
/// little before the letter is certain, and its last fades long after it. Never into the letters of
/// the word beside it; sound between two words' letters may be either's, so both words claim it.
fn audible(words: &mut [Word], levels: &[f32]) {
    const BEFORE: f64 = 0.16;
    const AFTER: f64 = 0.36;
    let step = LEVEL_SECONDS;
    let quiet = quiet(levels);
    let level = |at: f64| {
        let index = (at / step + 1e-6).max(0.0) as usize;
        levels
            .get(index.min(levels.len().saturating_sub(1)))
            .copied()
            .unwrap_or(f32::NEG_INFINITY)
    };
    for index in 0..words.len() {
        let (first, last) = words[index].letters_span();
        let before = match index.checked_sub(1) {
            Some(before) => words[before].letters_span().1,
            None => 0.0,
        };
        let floor = before.max(first - BEFORE);
        let mut start = first;
        while start - step > floor && level(start - step) > quiet {
            start -= step;
        }
        let ceiling = words.get(index + 1).map_or(last + AFTER, |next| {
            (last + AFTER).min(next.letters_span().0 - 2.0 * step)
        });
        let mut end = last;
        while end + step < ceiling && level(end) > quiet {
            end += step;
        }
        (words[index].start, words[index].end) = (start, end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steps written as text: a letter, `|` for a gap, `.` for nothing.
    fn steps(text: &str) -> Vec<Step> {
        text.chars()
            .map(|c| match c {
                '.' => Step::Nothing,
                '|' => Step::Gap,
                letter => Step::Letter(letter),
            })
            .collect()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn a_word_said_twice_and_a_doubled_letter_stay_as_they_were_said() {
        let quiet = vec![-90.0; 200];
        let found = words(&steps("aab.b..eer||a.b|.ab"), &quiet);
        let said: Vec<String> = found.iter().map(Word::text).collect();
        assert_eq!(said, ["abber", "ab", "ab"]);
        assert!(close(found[0].letters[1].at, 0.04));
        assert!(close(found[1].start, 0.24), "{found:?}");
    }

    #[test]
    fn a_long_silence_ends_a_word_the_model_wrote_no_gap_in() {
        let quiet = vec![-90.0; 200];
        let far = format!("und{}dann", ".".repeat(20));
        let near = format!("und{}dann", ".".repeat(5));
        assert_eq!(words(&steps(&far), &quiet).len(), 2);
        assert_eq!(words(&steps(&near), &quiet).len(), 1);
    }

    #[test]
    fn a_word_reaches_as_far_as_it_sounds_and_no_further_than_its_neighbour() {
        // "so" with letters from 0.40 s to 0.44 s, sounding from 0.35 s to 0.60 s; "da" right
        // after it at 1.00 s in one unbroken sound.
        let mut levels = vec![-90.0f32; 200];
        levels[35..60].fill(-30.0);
        let text = format!("{}so{}da", ".".repeat(20), ".".repeat(14));
        let mut heard = steps(&text);
        heard.insert(25, Step::Gap);
        let found = words(&heard, &levels);
        assert!(close(found[0].start, 0.35), "{found:?}");
        assert!(close(found[0].end, 0.60), "{found:?}");
        levels[35..110].fill(-30.0);
        let joined = words(&heard, &levels);
        assert!(joined[0].end <= joined[1].letters[0].at, "{joined:?}");
        assert!(joined[1].start >= joined[0].letters_span().1, "{joined:?}");
    }

    #[test]
    fn windows_answer_one_step_for_every_step_of_the_sound() {
        // Each step is told apart by the sample it begins at, so a window put together one step
        // off is seen.
        let samples: Vec<f32> = (0..WINDOW * 2 + 5 * RATE + 100)
            .map(|at| at as f32)
            .collect();
        let mut asked = Vec::new();
        let heard = windowed(
            &samples,
            &mut |at| {
                asked.push(at);
                true
            },
            &mut |window| {
                Ok(window
                    .chunks_exact(STEP)
                    .map(|chunk| {
                        let step = chunk[0] as u32 / STEP as u32;
                        Step::Letter(char::from_u32('a' as u32 + step % 26).expect("a letter"))
                    })
                    .collect())
            },
        )
        .expect("read whole");
        assert_eq!(asked, [0, WINDOW, WINDOW * 2]);
        assert_eq!(heard.len(), samples.len().div_ceil(STEP));
        for (index, step) in heard[..heard.len() - 1].iter().enumerate() {
            let letter = char::from_u32('a' as u32 + index as u32 % 26).expect("a letter");
            assert_eq!(*step, Step::Letter(letter), "step {index}");
        }
        assert_eq!(
            windowed(&samples, &mut |_| false, &mut |_| Ok(Vec::new())),
            Err("stopped".to_owned())
        );
    }

    #[test]
    fn the_names_of_the_letters_say_which_answer_is_which() {
        let names = r#"{"<pad>": 0, "|": 1, "ä": 3, "a": 2}"#;
        assert_eq!(
            vocabulary(names.as_bytes()),
            Ok(vec![
                Step::Nothing,
                Step::Gap,
                Step::Letter('a'),
                Step::Letter('ä')
            ])
        );
        assert!(vocabulary(br#"{"a": 7}"#).is_err());
    }

    #[test]
    fn a_quiet_recording_is_heard_like_a_loud_one() {
        let loud: Vec<f32> = (0..1600)
            .map(|at| (at as f32 * 0.3).sin() * 0.8 + 0.1)
            .collect();
        let quiet: Vec<f32> = loud.iter().map(|s| s * 0.25).collect();
        for (a, b) in evened(&loud).iter().zip(evened(&quiet)) {
            assert!((a - b).abs() < 1e-3);
        }
        assert!((levels(&[1.0; 160])[0]).abs() < 0.01);
    }

    #[test]
    fn what_is_quiet_follows_the_voice_and_the_room() {
        let recording = |room: f32, speech: f32| {
            let mut levels = vec![room; 600];
            levels.extend(vec![speech; 400]);
            quiet(&levels)
        };
        assert!(close(recording(-90.0, -20.0).into(), -48.0));
        assert!(close(recording(-90.0, -35.0).into(), -63.0));
        assert!(close(recording(-50.0, -20.0).into(), -42.0));
        assert!(close(recording(-22.0, -20.0).into(), -32.0));
    }
}
