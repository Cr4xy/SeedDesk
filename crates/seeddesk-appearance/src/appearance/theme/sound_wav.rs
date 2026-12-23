//! Pure-Rust bounded WAV PCM16/F32 decoder, linear resampler to `STREAM_RATE`
//! (48 kHz), verified `BundleAssetKind::Audio` loader, bounded cache, and
//! pre-decoded `SampleBank` for off-audio-thread theme sound playback.

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::bundle_assets::{
    seconds_text, size_text, AssetCheckError, Result as AssetResult, UNSUPPORTED_SAMPLE_AUDIO,
};
use super::sounds::{MAX_MILLISECONDS, STREAM_RATE};
use super::{
    bundle_assets, read_verified_bundle_file, repository, shipped_bundle_file, BundleAssetKind,
    BundleFileSource, Theme, ORIGINAL_NAME,
};

/// Minimum and maximum WAV sample rates accepted for theme bundle samples.
pub const MIN_SAMPLE_RATE: u32 = 8_000;
pub const MAX_SAMPLE_RATE: u32 = 192_000;

/// Maximum decoded bundle audio clips retained in the process-wide LRU cache.
pub const MAX_CACHED_BUNDLE_AUDIO: usize = 32;

/// Maximum decoded PCM memory retained across all cached bundle audio clips.
pub const MAX_CACHED_BUNDLE_AUDIO_BYTES: usize = 16 * 1024 * 1024;

/// Standard WAVE_FORMAT_EXTENSIBLE GUID tail for PCM (tag 1) and IEEE float (tag 3).
const EXTENSIBLE_GUID_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Decoded, finite, 48 kHz (`STREAM_RATE`) theme bundle audio clip.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAudio {
    /// Sample rate in Hz (always [`STREAM_RATE`]).
    pub rate: u32,
    /// `1` (mono) or `2` (interleaved L, R stereo).
    pub channels: u8,
    /// Finite normalized samples in `-1.0..=1.0`, interleaved when stereo.
    pub samples: Arc<[f32]>,
}

impl DecodedAudio {
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.samples.len() * std::mem::size_of::<f32>()
    }
}

#[derive(Clone, Copy, Debug)]
enum SampleEncoding {
    Pcm16,
    Float32,
}

#[derive(Clone, Copy, Debug)]
struct WavLayout {
    encoding: SampleEncoding,
    channels: u8,
    sample_rate: u32,
    block_align: usize,
    data_start: usize,
    data_len: usize,
    source_frames: usize,
}

fn le_u16(bytes: &[u8], at: usize) -> AssetResult<u16> {
    bytes
        .get(at..at + 2)
        .and_then(|slice| slice.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| AssetCheckError::new("the WAV header is truncated"))
}

fn le_u32(bytes: &[u8], at: usize) -> AssetResult<u32> {
    bytes
        .get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| AssetCheckError::new("the WAV header is truncated"))
}

fn parse_wav_layout(bytes: &[u8], max_bytes: u64, max_duration_ms: u64) -> AssetResult<WavLayout> {
    if bytes.len() as u64 > max_bytes {
        return Err(AssetCheckError::over_limit(format!(
            "the audio clip is {}, more than the {} allowed",
            size_text(bytes.len() as u64),
            size_text(max_bytes)
        )));
    }
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AssetCheckError::refused(
            "the audio clip is not a RIFF WAVE file",
            UNSUPPORTED_SAMPLE_AUDIO,
        ));
    }

    let mut fmt: Option<(SampleEncoding, u8, u32, usize)> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = le_u32(bytes, at + 4)? as usize;
        let body = at + 8;
        let end = body
            .checked_add(size)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| {
                AssetCheckError::new("the WAV chunk extends past the end of the file")
            })?;

        match id {
            b"fmt " => {
                if size < 16 {
                    return Err(AssetCheckError::new("the WAV format chunk is too short"));
                }
                let mut tag = le_u16(bytes, body)?;
                let channels = le_u16(bytes, body + 2)?;
                let sample_rate = le_u32(bytes, body + 4)?;
                let block_align = le_u16(bytes, body + 12)?;
                let bits = le_u16(bytes, body + 14)?;
                if tag == 0xFFFE {
                    if size < 40 {
                        return Err(AssetCheckError::new(
                            "the WAV extensible format chunk is too short",
                        ));
                    }
                    if bytes[body + 26..body + 40] != EXTENSIBLE_GUID_TAIL {
                        return Err(AssetCheckError::refused(
                            "the WAV uses an unsupported extensible subformat",
                            UNSUPPORTED_SAMPLE_AUDIO,
                        ));
                    }
                    tag = le_u16(bytes, body + 24)?;
                }
                let encoding = match (tag, bits) {
                    (1, 16) => SampleEncoding::Pcm16,
                    (3, 32) => SampleEncoding::Float32,
                    _ => {
                        return Err(AssetCheckError::refused(
                            format!("the WAV uses format tag {tag} at {bits} bits"),
                            UNSUPPORTED_SAMPLE_AUDIO,
                        ));
                    }
                };
                if channels != 1 && channels != 2 {
                    return Err(AssetCheckError::refused(
                        format!("the WAV declares {channels} channels; use mono or stereo"),
                        UNSUPPORTED_SAMPLE_AUDIO,
                    ));
                }
                if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
                    return Err(AssetCheckError::new(format!(
                        "the WAV sample rate {sample_rate} Hz is outside {MIN_SAMPLE_RATE}–{MAX_SAMPLE_RATE} Hz"
                    )));
                }
                let expected_align = channels.saturating_mul(bits / 8);
                if block_align == 0 || block_align != expected_align {
                    return Err(AssetCheckError::new(
                        "the WAV block alignment does not match its channels and bit depth",
                    ));
                }
                fmt = Some((
                    encoding,
                    channels as u8,
                    sample_rate,
                    usize::from(block_align),
                ));
            }
            b"data" => {
                let (encoding, channels, sample_rate, block_align) = fmt.ok_or_else(|| {
                    AssetCheckError::new("the WAV data chunk comes before its format chunk")
                })?;
                if size == 0 {
                    return Err(AssetCheckError::new("the WAV data chunk holds no audio"));
                }
                if !size.is_multiple_of(block_align) {
                    return Err(AssetCheckError::new(
                        "the WAV data chunk ends in the middle of an audio frame",
                    ));
                }
                let source_frames = size / block_align;
                let max_frames_num = u128::from(max_duration_ms) * u128::from(sample_rate);
                let actual_frames_num = (source_frames as u128) * 1_000;
                if actual_frames_num > max_frames_num {
                    let duration_ms = ((actual_frames_num + u128::from(sample_rate) - 1)
                        / u128::from(sample_rate)) as u64;
                    return Err(AssetCheckError::over_limit(format!(
                        "the sound lasts {}, longer than the {} allowed",
                        seconds_text(duration_ms),
                        seconds_text(max_duration_ms)
                    )));
                }
                return Ok(WavLayout {
                    encoding,
                    channels,
                    sample_rate,
                    block_align,
                    data_start: body,
                    data_len: size,
                    source_frames,
                });
            }
            _ => {}
        }

        at = end
            .checked_add(size & 1)
            .ok_or_else(|| AssetCheckError::new("the WAV chunk offset overflows"))?;
    }

    Err(AssetCheckError::new("the WAV has no data chunk"))
}

fn read_sample(encoding: SampleEncoding, bytes: &[u8]) -> AssetResult<f32> {
    match encoding {
        SampleEncoding::Pcm16 => {
            let value = i16::from_le_bytes([bytes[0], bytes[1]]);
            Ok(f32::from(value) / 32_768.0)
        }
        SampleEncoding::Float32 => {
            let value = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if !value.is_finite() {
                return Err(AssetCheckError::new(
                    "the WAV sound contains a non-finite floating-point sample",
                ));
            }
            Ok(value.clamp(-1.0, 1.0))
        }
    }
}

/// Validates a WAV clip's structure, supported encoding (16-bit PCM or 32-bit
/// IEEE float, mono or stereo), bounded duration, and finite sample values
/// without allocating a resampled output buffer.
pub fn validate_wav_pcm(bytes: &[u8], max_bytes: u64, max_duration_ms: u64) -> AssetResult<()> {
    let layout = parse_wav_layout(bytes, max_bytes, max_duration_ms)?;
    if matches!(layout.encoding, SampleEncoding::Float32) {
        let data = &bytes[layout.data_start..layout.data_start + layout.data_len];
        for chunk in data.as_chunks::<4>().0 {
            let value = f32::from_le_bytes(*chunk);
            if !value.is_finite() {
                return Err(AssetCheckError::new(
                    "the WAV sound contains a non-finite floating-point sample",
                ));
            }
        }
    }
    Ok(())
}

/// Decodes a bounded 16-bit PCM or 32-bit float WAV (mono or stereo) and
/// linearly resamples it to [`STREAM_RATE`] (48 kHz).
pub fn decode_wav_resampled(
    bytes: &[u8],
    max_bytes: u64,
    max_duration_ms: u64,
) -> AssetResult<DecodedAudio> {
    let layout = parse_wav_layout(bytes, max_bytes, max_duration_ms)?;
    let data = &bytes[layout.data_start..layout.data_start + layout.data_len];
    let channels = usize::from(layout.channels);
    let sample_width = layout.block_align / channels;

    let mut source = Vec::new();
    let total_source_samples = layout
        .source_frames
        .checked_mul(channels)
        .ok_or_else(|| AssetCheckError::new("the WAV sample count overflows"))?;
    source
        .try_reserve_exact(total_source_samples)
        .map_err(|_| AssetCheckError::new("not enough memory to decode the WAV sound"))?;
    for frame in data.chunks_exact(layout.block_align) {
        for ch in 0..channels {
            let offset = ch * sample_width;
            source.push(read_sample(
                layout.encoding,
                &frame[offset..offset + sample_width],
            )?);
        }
    }

    if layout.sample_rate == STREAM_RATE {
        return Ok(DecodedAudio {
            rate: STREAM_RATE,
            channels: layout.channels,
            samples: Arc::from(source),
        });
    }

    let max_out_frames = ((u128::from(STREAM_RATE) * u128::from(max_duration_ms)) / 1_000) as usize;
    let out_frames = (((layout.source_frames as u128) * u128::from(STREAM_RATE)
        + u128::from(layout.sample_rate) / 2)
        / u128::from(layout.sample_rate))
    .max(1)
    .min(max_out_frames as u128) as usize;
    let out_samples = out_frames
        .checked_mul(channels)
        .ok_or_else(|| AssetCheckError::new("the resampled WAV length overflows"))?;
    let mut resampled = Vec::new();
    resampled
        .try_reserve_exact(out_samples)
        .map_err(|_| AssetCheckError::new("not enough memory to resample the WAV sound"))?;

    let ratio = f64::from(layout.sample_rate) / f64::from(STREAM_RATE);
    let last_src = layout.source_frames.saturating_sub(1);
    for out_frame in 0..out_frames {
        let pos = out_frame as f64 * ratio;
        let idx = (pos.floor() as usize).min(last_src);
        let next = (idx + 1).min(last_src);
        let frac = (pos - idx as f64) as f32;
        for ch in 0..channels {
            let s0 = source[idx * channels + ch];
            let s1 = source[next * channels + ch];
            resampled.push((s0 + (s1 - s0) * frac).clamp(-1.0, 1.0));
        }
    }

    Ok(DecodedAudio {
        rate: STREAM_RATE,
        channels: layout.channels,
        samples: Arc::from(resampled),
    })
}

/// Resolved declarative audio sample asset for a theme (shipped or Asset
/// Repository), carrying everything audio workers need to verify and decode
/// off the main/audio threads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeBundleAudio {
    pub theme_name: String,
    pub asset_id: String,
    pub path: String,
    pub sha256: String,
    pub max_bytes: u64,
    pub source: BundleFileSource,
}

impl ThemeBundleAudio {
    /// Resolves `asset_id` in `theme`'s bundle using this thread's adopted
    /// repository catalogue (`repository::available()`).
    #[must_use]
    pub fn for_theme(theme: &Theme, asset_id: &str) -> Option<Self> {
        Self::for_theme_with_home(theme, asset_id, None)
    }

    /// Resolves `asset_id` in `theme`'s bundle, falling back to a stamp-checked
    /// catalogue lookup under `home` for standalone/worker processes.
    #[must_use]
    pub fn for_theme_with_home(theme: &Theme, asset_id: &str, home: Option<&Path>) -> Option<Self> {
        if theme.name == ORIGINAL_NAME {
            return None;
        }
        if let Some((repo, id)) = repository::split_reference(&theme.name) {
            let entry = repository::resolve_entry_with_home(&theme.name, home)?;
            let commit = entry.commit.as_deref()?;
            let bundle = theme.bundle.as_ref().or(entry.theme.bundle.as_ref())?;
            let asset = bundle.audio_asset(asset_id)?;
            return Some(Self {
                theme_name: theme.name.clone(),
                asset_id: asset.id.clone(),
                path: asset.path.clone(),
                sha256: asset.sha256.clone(),
                max_bytes: asset.max_bytes,
                source: BundleFileSource::Repository {
                    repository: repo.to_owned(),
                    id: id.to_owned(),
                    commit: commit.to_owned(),
                    preview: entry.preview_owner.is_some(),
                },
            });
        }
        let bundle = theme.bundle.as_ref()?;
        let asset = bundle.audio_asset(asset_id)?;
        shipped_bundle_file(&theme.name, &asset.path)?;
        Some(Self {
            theme_name: theme.name.clone(),
            asset_id: asset.id.clone(),
            path: asset.path.clone(),
            sha256: asset.sha256.clone(),
            max_bytes: asset.max_bytes,
            source: BundleFileSource::Shipped,
        })
    }

    /// Reads and verifies the raw WAV bytes under `home`, enforcing relative
    /// path, trust budget, SHA-256 integrity, and bounded WAV sample checks.
    pub fn read_bytes(&self, home: Option<&Path>) -> Result<Cow<'static, [u8]>, String> {
        let (bytes, budgets) = read_verified_bundle_file(
            &self.theme_name,
            &self.source,
            &self.path,
            &self.sha256,
            self.max_bytes,
            BundleAssetKind::Audio,
            home,
        )?;
        bundle_assets::validate_sample_audio_wav(&bytes, &budgets)
            .map_err(|error| format!("The theme sound sample was refused: {error}"))?;
        Ok(bytes)
    }

    /// Verifies and decodes this WAV sample directly (bypassing cache),
    /// resampling to [`STREAM_RATE`] (48 kHz).
    pub fn decode(&self, home: Option<&Path>) -> Result<DecodedAudio, String> {
        let (bytes, budgets) = read_verified_bundle_file(
            &self.theme_name,
            &self.source,
            &self.path,
            &self.sha256,
            self.max_bytes,
            BundleAssetKind::Audio,
            home,
        )?;
        let limit = self.max_bytes.min(budgets.max_audio_bytes);
        let max_ms = u64::from(MAX_MILLISECONDS).min(budgets.max_audio_duration_ms);
        decode_wav_resampled(&bytes, limit, max_ms)
            .map_err(|error| format!("The theme sound sample was refused: {error}"))
    }

    /// Verifies and decodes this WAV sample through the bounded process-wide
    /// LRU cache.
    pub fn load_decoded(&self, home: Option<&Path>) -> Result<DecodedAudio, String> {
        let key = AudioCacheKey {
            home: match &self.source {
                BundleFileSource::Shipped => None,
                BundleFileSource::Repository { .. } => home.map(Path::to_path_buf),
            },
            theme_name: self.theme_name.clone(),
            source: self.source.clone(),
            path: self.path.clone(),
            sha256: self.sha256.clone(),
        };
        if let Some(cached) = audio_cache_get(&key) {
            return Ok(cached);
        }
        let decoded = self.decode(home)?;
        audio_cache_insert(key, decoded.clone());
        Ok(decoded)
    }
}

/// Fingerprint of every `Sound::Sample` asset resolved for `theme` (asset ID,
/// path, SHA-256, max_bytes, and shipped/repository commit source). Comparing
/// this detects WAV-only updates and theme switches with identical `sounds` JSON.
pub type ThemeSampleFingerprint = Vec<(String, Option<ThemeBundleAudio>)>;

/// Computes the resolved sample-asset fingerprint for `theme` under `home`
/// without reading or decoding WAV bytes from disk.
#[must_use]
pub fn theme_sample_fingerprint(theme: &Theme, home: Option<&Path>) -> ThemeSampleFingerprint {
    let mut seen = BTreeMap::new();
    for (_, asset_id) in theme.sounds.referenced_sample_assets() {
        seen.entry(asset_id.to_owned())
            .or_insert_with(|| ThemeBundleAudio::for_theme_with_home(theme, asset_id, home));
    }
    seen.into_iter().collect()
}

/// Verified, decoded 48 kHz bundle audio samples prepared for one theme off the
/// audio render thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SampleBank {
    samples: BTreeMap<String, DecodedAudio>,
}

impl SampleBank {
    /// Verifies and decodes every `Sound::Sample` asset referenced by `theme`
    /// (events, typing, and ambient layers). Invalid or unreadable assets are
    /// omitted so runtime playback falls back cleanly to silence.
    #[must_use]
    pub fn load_for_theme(theme: &Theme, home: Option<&Path>) -> Self {
        let mut samples = BTreeMap::new();
        for (_, asset_id) in theme.sounds.referenced_sample_assets() {
            if samples.contains_key(asset_id) {
                continue;
            }
            let Some(audio) = ThemeBundleAudio::for_theme_with_home(theme, asset_id, home) else {
                continue;
            };
            if let Ok(decoded) = audio.load_decoded(home) {
                samples.insert(asset_id.to_owned(), decoded);
            }
        }
        Self { samples }
    }

    #[must_use]
    pub fn from_entries(entries: impl IntoIterator<Item = (String, DecodedAudio)>) -> Self {
        Self {
            samples: entries.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn get(&self, asset_id: &str) -> Option<&DecodedAudio> {
        self.samples.get(asset_id)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioCacheKey {
    home: Option<PathBuf>,
    theme_name: String,
    source: BundleFileSource,
    path: String,
    sha256: String,
}

struct CachedAudioEntry {
    key: AudioCacheKey,
    decoded: DecodedAudio,
    bytes: usize,
}

#[derive(Default)]
struct BundleAudioCache {
    entries: VecDeque<CachedAudioEntry>,
    total_bytes: usize,
}

impl BundleAudioCache {
    fn get(&mut self, key: &AudioCacheKey) -> Option<DecodedAudio> {
        let position = self.entries.iter().position(|entry| &entry.key == key)?;
        let entry = self.entries.remove(position)?;
        let decoded = entry.decoded.clone();
        self.entries.push_back(entry);
        Some(decoded)
    }

    fn insert(&mut self, key: AudioCacheKey, decoded: DecodedAudio) {
        let bytes = decoded.byte_len();
        if bytes > MAX_CACHED_BUNDLE_AUDIO_BYTES {
            return;
        }
        let existing = self.entries.iter().position(|entry| entry.key == key);
        if let Some(old) = existing.and_then(|position| self.entries.remove(position)) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= MAX_CACHED_BUNDLE_AUDIO
            || self.total_bytes.saturating_add(bytes) > MAX_CACHED_BUNDLE_AUDIO_BYTES
        {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push_back(CachedAudioEntry {
            key,
            decoded,
            bytes,
        });
    }
}

static AUDIO_CACHE: Mutex<BundleAudioCache> = Mutex::new(BundleAudioCache {
    entries: VecDeque::new(),
    total_bytes: 0,
});

fn audio_cache_get(key: &AudioCacheKey) -> Option<DecodedAudio> {
    AUDIO_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
}

fn audio_cache_insert(key: AudioCacheKey, decoded: DecodedAudio) {
    AUDIO_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, decoded);
}
