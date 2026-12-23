//! `footage.wav`, what a person at the recorded desktop would have heard, as
//! long as the video to the sample. The generation's journal holds every
//! sound it asked for, whole (`crates/seeddesk-shell-status/src/sound.rs`);
//! the desktop's own renderers make them here, on the recording's clock
//! instead of a sound server's.

use super::sidecar;
use anyhow::{anyhow, Context, Result};
use seeddesk_ui::appearance::theme::{
    self, repository,
    sounds::{
        Ambient, BedTarget, RenderOptions, Rendered, SampleBank, Sound, ThemeStream,
        MAX_EVENT_SOUNDS_AT_ONCE, STREAM_RATE,
    },
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(super) const AUDIO_FILE: &str = "footage.wav";
const CHANNELS: usize = 2;
const SAMPLE_BYTES: usize = 2;
/// How many frames are mixed at a time, at most.
const BLOCK: u64 = 4_800;
/// The bed's chance events differ each session; a recording's never do.
const SEED: u64 = 0;

/// One line of the generation's journal.
#[derive(serde::Deserialize)]
struct Line {
    wall_nanos: u64,
    #[serde(flatten)]
    entry: Entry,
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Entry {
    Event {
        event: String,
        theme: String,
        sound: Sound,
        seed: u64,
        pan: f64,
    },
    Keystroke {
        event: String,
        theme: String,
        sound: Sound,
    },
    Bed {
        #[serde(default)]
        theme: Option<String>,
        ambient: Option<Ambient>,
        level: f64,
        immediate: bool,
    },
}

/// Everything the desktop sounded, each with the nanosecond it began, from
/// the first recorded frame; the background bed may have begun before it.
pub(super) struct Soundtrack(Vec<(i128, Entry)>);

impl Soundtrack {
    /// Reads the journal; `origin` is the wall clock at the first frame.
    pub(super) fn read(journal: &str, origin: Duration) -> Result<Self> {
        let mut entries = Vec::new();
        for line in journal.lines() {
            let line: Line =
                serde_json::from_str(line).context("read a sound the generation played")?;
            let at = i128::from(line.wall_nanos) - i128::try_from(origin.as_nanos())?;
            // What the desktop played while it came up is no part of this; a
            // bed that began then is still playing.
            if at >= 0 || matches!(line.entry, Entry::Bed { .. }) {
                entries.push((at, line.entry));
            }
        }
        entries.sort_by_key(|(at, _)| *at);
        Ok(Self(entries))
    }

    /// The sounds by name, for the sidecar.
    pub(super) fn named(&self) -> Vec<sidecar::Sound> {
        self.0
            .iter()
            .filter_map(|(at, entry)| match entry {
                Entry::Event { event, theme, .. } | Entry::Keystroke { event, theme, .. } => {
                    Some(sidecar::Sound {
                        event: event.clone(),
                        theme: theme.clone(),
                        time: Duration::from_nanos(u64::try_from(*at).ok()?).as_secs_f64(),
                    })
                }
                Entry::Bed { .. } => None,
            })
            .collect()
    }

    /// Mixes `length` frames and hands them on in order, a block at a time.
    pub(super) fn mix(&self, length: u64, mut out: impl FnMut(&[i16]) -> Result<()>) -> Result<()> {
        let length = i128::from(length);
        let mut stream = ThemeStream::new(SEED);
        let mut voices: Vec<Voice> = Vec::new();
        let home = repository::bundle_home();
        let mut sample_banks: BTreeMap<String, Arc<SampleBank>> = BTreeMap::new();
        let mut samples_for = |theme_name: &str| -> Arc<SampleBank> {
            if let Some(bank) = sample_banks.get(theme_name) {
                return Arc::clone(bank);
            }
            let bank = if let Some(entry) = repository::available()
                .find(theme_name)
                .cloned()
                .or_else(|| {
                    home.as_deref().and_then(|home| {
                        let mut cache = repository::CatalogueCache::new(home.to_path_buf());
                        let _ = cache.refresh();
                        cache.snapshot().find(theme_name).cloned()
                    })
                }) {
                Arc::new(SampleBank::load_for_theme(&entry.theme, home.as_deref()))
            } else if let Some(theme) = theme::named(theme_name) {
                Arc::new(SampleBank::load_for_theme(&theme, home.as_deref()))
            } else {
                Arc::default()
            };
            sample_banks.insert(theme_name.to_owned(), Arc::clone(&bank));
            bank
        };
        let mut entries = self
            .0
            .iter()
            .map(|(at, entry)| (frame_at(*at), entry))
            .peekable();
        let mut at = entries.peek().map_or(0, |(first, _)| (*first).min(0));
        let mut streamed = vec![0_i16; usize::try_from(BLOCK)? * CHANNELS];
        let mut mixed = streamed.clone();
        while at < length {
            while let Some((_, entry)) = entries.next_if(|(begins, _)| *begins <= at) {
                match entry {
                    Entry::Event {
                        event,
                        theme,
                        sound,
                        seed,
                        pan,
                    } => {
                        let options = RenderOptions {
                            seed: *seed,
                            pan: *pan,
                        };
                        let rendered = if matches!(sound, Sound::Sample { .. }) {
                            let bank = samples_for(theme);
                            sound.render_with_samples(options, Some(&bank))
                        } else {
                            sound.render_with(options)
                        }
                        .map_err(|reason| anyhow!("the sound {event}: {reason}"))?;
                        if let Some(rendered) = rendered {
                            if voices.len() < MAX_EVENT_SOUNDS_AT_ONCE {
                                voices.push(Voice { rendered, at: 0 });
                            }
                        }
                    }
                    Entry::Keystroke { theme, sound, .. } => {
                        if matches!(sound, Sound::Sample { .. }) {
                            stream.set_samples(samples_for(theme));
                        }
                        stream.strike(sound);
                    }
                    Entry::Bed {
                        theme,
                        ambient,
                        level,
                        immediate,
                    } => {
                        let bank = theme.as_deref().map(&mut samples_for).unwrap_or_default();
                        stream
                            .settle_with_samples(
                                ambient.as_ref(),
                                bank,
                                BedTarget {
                                    level: *level,
                                    immediate: *immediate,
                                },
                            )
                            .map_err(|reason| anyhow!("the background sounds: {reason}"))?;
                    }
                }
            }
            // Up to the next sound, so each begins on its own sample, and up
            // to the first recorded frame, before which nothing is kept.
            let end = (at + i128::from(BLOCK))
                .min(if at < 0 { 0 } else { length })
                .min(entries.peek().map_or(length, |(begins, _)| *begins));
            let samples = usize::try_from(end - at)? * CHANNELS;
            let streamed = &mut streamed[..samples];
            stream.fill(streamed);
            if at >= 0 {
                let mixed = &mut mixed[..samples];
                for (frame, stream) in mixed
                    .as_chunks_mut::<CHANNELS>()
                    .0
                    .iter_mut()
                    .zip(streamed.as_chunks::<CHANNELS>().0)
                {
                    let mut sum = [f64::from(stream[0]), f64::from(stream[1])];
                    voices.retain_mut(|voice| voice.add(&mut sum));
                    for (sample, value) in frame.iter_mut().zip(sum) {
                        // A sound server mixes whole sounds the same way.
                        *sample = value
                            .round()
                            .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
                            as i16;
                    }
                }
                out(mixed)?;
            }
            at = end;
        }
        Ok(())
    }

    /// Writes `footage.wav` into `directory`, if one is named, as long as
    /// `frames` of the video, and says what it holds.
    pub(super) fn write(
        &self,
        directory: Option<&Path>,
        frames: u64,
        refresh_mhz: u64,
    ) -> Result<sidecar::Audio> {
        let samples = length(frames, refresh_mhz);
        let replacing = directory
            .map(|directory| seeddesk_atomic_file::Replacing::create(directory.join(AUDIO_FILE)))
            .transpose()?;
        let mut file = replacing
            .as_ref()
            .map(|replacing| BufWriter::new(replacing.file()));
        let mut digest = Sha256::new();
        let mut write = |bytes: &[u8]| -> Result<()> {
            digest.update(bytes);
            if let Some(file) = &mut file {
                file.write_all(bytes).context("write the sound")?;
            }
            Ok(())
        };
        write(&header(samples))?;
        let mut bytes = Vec::new();
        self.mix(samples, |block| {
            bytes.clear();
            bytes.extend(block.iter().flat_map(|sample| sample.to_le_bytes()));
            write(&bytes)
        })?;
        if let Some(file) = &mut file {
            file.flush().context("write the sound")?;
        }
        drop(file);
        if let Some(replacing) = replacing {
            replacing.commit()?;
        }
        Ok(sidecar::Audio {
            file: AUDIO_FILE,
            codec: "pcm_s16le",
            rate: STREAM_RATE,
            channels: CHANNELS,
            samples,
            sha256: super::player::hex(&digest.finalize()),
        })
    }
}

/// The audio frames as long as `frames` of a video at `refresh_mhz`, to the
/// nearest one.
pub(super) fn length(frames: u64, refresh_mhz: u64) -> u64 {
    let per_thousand_seconds = u128::from(STREAM_RATE) * 1_000;
    let refresh = u128::from(refresh_mhz);
    u64::try_from((u128::from(frames) * per_thousand_seconds + refresh / 2) / refresh)
        .expect("a recording shorter than centuries")
}

fn frame_at(nanos: i128) -> i128 {
    (nanos * i128::from(STREAM_RATE) + 500_000_000).div_euclid(1_000_000_000)
}

/// One event sound being heard.
struct Voice {
    rendered: Rendered,
    /// How many of the recording's frames of it were heard.
    at: usize,
}

impl Voice {
    /// Adds this sound's next frame; false once it has ended. A mono sound
    /// is heard in both speakers alike, as a sound server plays it.
    fn add(&mut self, sum: &mut [f64; CHANNELS]) -> bool {
        let channels = usize::from(self.rendered.channels);
        let length = self.rendered.samples.len() / channels;
        let position = self.at * self.rendered.rate as usize;
        let (frame, part) = (
            position / STREAM_RATE as usize,
            position % STREAM_RATE as usize,
        );
        if frame >= length {
            return false;
        }
        let part = part as f64 / f64::from(STREAM_RATE);
        for (side, sum) in sum.iter_mut().enumerate() {
            let sample = |offset: isize| {
                frame
                    .checked_add_signed(offset)
                    .filter(|frame| *frame < length)
                    .map_or(0.0, |frame| {
                        f64::from(self.rendered.samples[frame * channels + side.min(channels - 1)])
                    })
            };
            *sum += if part == 0.0 {
                sample(0)
            } else {
                between([sample(-1), sample(0), sample(1), sample(2)], part)
            };
        }
        self.at += 1;
        true
    }
}

/// The cubic through four neighbouring samples, `part` of the way from the
/// second to the third: for the few sounds defined at 44.1 kHz.
fn between([before, from, to, after]: [f64; 4], part: f64) -> f64 {
    let slope = (to - before) / 2.0;
    let next_slope = (after - from) / 2.0;
    let square = 3.0 * (to - from) - 2.0 * slope - next_slope;
    let cube = 2.0 * (from - to) + slope + next_slope;
    from + part * (slope + part * (square + part * cube))
}

/// A canonical PCM WAV header. Past the 4 GiB its sizes can state, six hours
/// on, they say as much as they can and readers go on to the file's end.
fn header(frames: u64) -> Vec<u8> {
    let frame_bytes = CHANNELS * SAMPLE_BYTES;
    let data = frames.saturating_mul(frame_bytes as u64);
    let size = |bytes: u64| u32::try_from(bytes).unwrap_or(u32::MAX).to_le_bytes();
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend(size(data.saturating_add(36)));
    header.extend(b"WAVEfmt ");
    header.extend(16_u32.to_le_bytes());
    header.extend(1_u16.to_le_bytes());
    header.extend((CHANNELS as u16).to_le_bytes());
    header.extend(STREAM_RATE.to_le_bytes());
    header.extend((STREAM_RATE * frame_bytes as u32).to_le_bytes());
    header.extend((frame_bytes as u16).to_le_bytes());
    header.extend((8 * SAMPLE_BYTES as u16).to_le_bytes());
    header.extend(b"data");
    header.extend(size(data));
    header
}

#[cfg(test)]
#[path = "audio_tests.rs"]
pub(in crate::compositor) mod tests;
