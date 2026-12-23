//! Sample generation (`chime`) is separated from playback (`Alarm`) so unit tests need no sound
//! server. Window and background halves share it, and rings auto-stop after `Alarm::ROUNDS` rounds.

use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, WorkerReply};
use seeddesk_sound::{self as sound, Channels, Client, Clip, Setup, StreamSpec};
use seeddesk_wait as wait;

pub const RATE: u32 = 44_100;

const CLIENT: Client = Client {
    name: "Stopwatch",
    id: "org.seeddesk.Stopwatch",
    icon: None,
};

/// Large 400 ms buffer prevents underrun gaps on busy machines without delaying silence, because
/// ending the stream stops server playback immediately.
const STREAM: StreamSpec = StreamSpec {
    rate: RATE,
    channels: Channels::Mono,
    buffer: Duration::from_millis(400),
    block: Duration::from_millis(100),
    // Must be true or the server will not report when the last round finishes playing.
    prebuffered: true,
    name: "Countdown",
    role: None,
};

/// How long the alarm's thread waits for the server to ask for more.
/// Silencing never waits for it.
const LISTEN: Duration = Duration::from_secs(1);

/// A major, in a warm middle register: A4, C#5, E5. The melody and its
/// repetition draw attention without the old high bell register.
#[cfg(test)]
const NOTES: [f64; 3] = [440.0, 554.37, 659.25];

/// Give each note time to be heard before the next one joins its tail.
#[cfg(test)]
const SPREAD: f64 = 0.28;

/// One phrase and a quiet pause. Keep the overall alarm's duration unchanged.
#[cfg(test)]
const ROUND_SECONDS: f64 = 2.8;

/// A note's tail fades fully to zero before the pause, with no abrupt cutoff.
#[cfg(test)]
const NOTE_SECONDS: f64 = 1.3;
#[cfg(test)]
const RELEASE: f64 = 0.3;

/// Seconds to decay to 1/e of the initial level.
#[cfg(test)]
const DECAY: f64 = 0.36;

/// A rounded 45 ms rise softens the onset as well as avoiding a click.
#[cfg(test)]
const ATTACK: f64 = 0.045;

/// Target peak amplitude (0.32) leaves headroom so a sound server boosting gain does not clip the
/// alarm.
#[cfg(test)]
const PEAK: f64 = 0.32;

/// One round of the alarm, as the raw samples its stream carries: signed
/// sixteen-bit, one channel, little-endian, at [`RATE`].
#[must_use]
#[cfg(test)]
fn original_chime() -> Vec<u8> {
    let count = (ROUND_SECONDS * f64::from(RATE)).round().max(1.0) as usize;
    let mut wave = vec![0.0_f64; count];
    for (voice, note) in NOTES.iter().enumerate() {
        strike_note(&mut wave, *note, SPREAD * voice as f64);
    }
    normalize(&mut wave);
    let mut bytes = Vec::with_capacity(wave.len() * 2);
    for value in wave {
        bytes.extend_from_slice(&sound::pcm::sixteen(value).to_le_bytes());
    }
    bytes
}

#[cfg(test)]
pub fn chime() -> Vec<u8> {
    render_chime(0)
        .map(|sound| {
            sound
                .samples
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
fn render_chime(seed: u64) -> Option<seeddesk_ui::appearance::theme::sounds::Rendered> {
    if !seeddesk_ui::appearance::event_sounds() {
        return None;
    }
    let home = seeddesk_ui::appearance::theme::repository::bundle_home();
    seeddesk_ui::appearance::theme::with(|theme| {
        theme.sounds.countdown.render_for_theme(
            theme,
            seeddesk_ui::appearance::theme::sounds::RenderOptions { seed, pan: 0.0 },
            home.as_deref(),
        )
    })
    .ok()
    .flatten()
}

#[cfg(test)]
fn stream_for(rendered: &seeddesk_ui::appearance::theme::sounds::Rendered) -> StreamSpec {
    stream_for_channels(rendered.rate, rendered.channels)
}

fn stream_for_channels(rate: u32, channels: u8) -> StreamSpec {
    StreamSpec {
        rate,
        channels: if channels == 2 {
            Channels::Stereo
        } else {
            Channels::Mono
        },
        ..STREAM
    }
}

/// Adds a struck note at `start` seconds with a fast-decaying octave overtone for onset character
/// and a soft tail.
#[cfg(test)]
fn strike_note(wave: &mut [f64], hertz: f64, start: f64) {
    let rate = f64::from(RATE);
    let first = (start * rate).round().max(0.0) as usize;
    let step = std::f64::consts::TAU / rate;
    for (offset, value) in wave.iter_mut().skip(first).enumerate() {
        let seconds = offset as f64 / rate;
        if seconds >= NOTE_SECONDS {
            break;
        }
        let decay = (-seconds / DECAY).exp();
        let release = rise((NOTE_SECONDS - seconds) / RELEASE);
        let overtone = 0.12 * (-seconds / 0.14).exp();
        let phase = step * hertz * offset as f64;
        *value += rise(seconds / ATTACK)
            * decay
            * release
            * (phase.sin() + overtone * (phase * 2.0).sin());
    }
}

#[cfg(test)]
fn rise(fraction: f64) -> f64 {
    0.5 - 0.5 * (std::f64::consts::PI * fraction.clamp(0.0, 1.0)).cos()
}

/// Scales the wave to `PEAK` because overlapping notes sum to a phase-dependent peak.
#[cfg(test)]
fn normalize(wave: &mut [f64]) {
    let loudest = wave
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    if loudest <= f64::EPSILON {
        return;
    }
    let scale = PEAK / loudest;
    for value in wave.iter_mut() {
        *value *= scale;
    }
}

// When something happened on the worker: milliseconds since the Unix
// epoch, as every other moment in this app is kept.
use crate::model::Moment;

#[derive(Clone, Debug)]
pub struct Prepared {
    pub rate: u32,
    pub channels: u8,
    pub pcm: Arc<[u8]>,
    key: RenderKey,
}

#[derive(Clone, Debug, PartialEq)]
struct RenderKey {
    signature: Signature,
    seed: u64,
    rate: u32,
    channels: u8,
}

fn reusable_across_seeds(sound: &seeddesk_ui::appearance::theme::sounds::Sound) -> bool {
    use seeddesk_ui::appearance::theme::sounds::{Envelope, Sound, Waveform};
    match sound {
        Sound::Bundled { .. } => true,
        Sound::Sample { variation, .. } => variation.is_none(),
        // A conservative subset of legacy definitions, including Original:
        // no enhanced voice, synthesis, envelope or noise can use the seed.
        Sound::Synthesized(synth) => {
            synth.synthesis.is_none()
                && synth.notes.iter().all(|note| note.voice.is_none())
                && matches!(synth.waveform, Waveform::Sine)
                && matches!(
                    synth.envelope,
                    Envelope::Bell { .. } | Envelope::RaisedCosine
                )
        }
        Sound::Silent => false,
    }
}

/// What a sound depends on. Two readings with the same signature make the
/// same samples, so a change of colours or fonts renders nothing again.
#[derive(Clone, Debug, PartialEq)]
struct Signature {
    event_sounds: bool,
    countdown: seeddesk_ui::appearance::theme::sounds::Sound,
    sample: Option<seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio>,
    home: Option<std::path::PathBuf>,
}

#[derive(Debug)]
pub struct Policy {
    /// Nothing to play: event sounds are off, or the theme's countdown is
    /// silent or could not be rendered.
    pub sound: Option<Prepared>,
    signature: Signature,
    pub observed_at: Moment,
}

/// Published atomically before and after each read so a stalled read leaves pending status visible
/// and a failed read keeps `last_valid`.
#[derive(Clone, Debug, Default)]
pub struct SourceState {
    pub sequence: u64,
    pub last_valid: Option<Arc<Policy>>,
    pub pending_since: Option<Moment>,
    pub error: Option<(Moment, String)>,
}

#[derive(Clone, Debug)]
pub struct Failure {
    pub reason: String,
    pub retry: bool,
}

pub type Loader =
    Box<dyn FnMut() -> Result<seeddesk_ui::appearance::Snapshot, Failure> + Send + 'static>;
pub type Watcher = Box<dyn FnMut() -> std::io::Result<wait::Paths> + Send + 'static>;

/// Exponential backoff from 200 ms up to 60 s after consecutive failures; healthy settings are
/// event-driven and never polled.
#[must_use]
pub fn retry_after(failures: u32) -> Duration {
    let doubled = 200_u64.saturating_mul(1_u64 << failures.saturating_sub(1).min(16));
    if doubled > 51_200 {
        Duration::from_secs(60)
    } else {
        Duration::from_millis(doubled)
    }
}

/// Shared failure-only retry schedule for reads and watches. Permanently damaged content is never
/// retried by timer—only by a file change, explicit ask, or reconstructed watch.
#[derive(Debug, Default)]
struct Schedule {
    failures: u32,
    at: Option<Instant>,
    damaged: bool,
}

impl Schedule {
    fn due(&mut self, now: Instant) -> bool {
        if self.at.is_some_and(|at| now >= at) {
            self.at = None;
            true
        } else {
            false
        }
    }
    fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.at = Some(now + retry_after(self.failures));
    }
    fn healthy(&mut self) {
        self.failures = 0;
        self.at = None;
    }
    fn changed(&mut self) {
        self.damaged = false;
    }
}

/// Background worker isolating potentially hanging settings I/O and rendering from clock actions;
/// dropping signals stop without waiting.
pub struct SoundSource {
    state: Arc<Mutex<SourceState>>,
    changed: Arc<wait::Wake>,
    revalidate: Arc<wait::Wake>,
    stop: Arc<wait::Flag>,
    seen: u64,
}

impl SoundSource {
    pub fn for_session() -> std::io::Result<Self> {
        match seeddesk_ui::appearance::Store::for_session() {
            Ok(store) => {
                let reading = store.clone();
                Self::start(
                    Box::new(move || {
                        reading.load_classified().map_err(|error| {
                            let retry =
                                matches!(error, seeddesk_ui::appearance::LoadError::Retryable(_));
                            Failure {
                                reason: error.message(),
                                retry,
                            }
                        })
                    }),
                    Some(Box::new(move || {
                        wait::Paths::new([store.path(), store.theme_path()])
                    })),
                    crate::background::now,
                )
            }
            // No home to read settings below: a failure no retry repairs,
            // and no permission to guess at the sound.
            Err(reason) => Self::start(
                Box::new(move || {
                    Err(Failure {
                        reason: reason.clone(),
                        retry: false,
                    })
                }),
                None,
                crate::background::now,
            ),
        }
    }

    pub fn start(
        load: Loader,
        watch: Option<Watcher>,
        now: fn() -> Moment,
    ) -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new(SourceState::default()));
        let changed = Arc::new(wait::Wake::new()?);
        let revalidate = Arc::new(wait::Wake::new()?);
        let stop = Arc::new(wait::Flag::new()?);
        let worker = Worker {
            state: state.clone(),
            changed: changed.clone(),
            revalidate: revalidate.clone(),
            stop: stop.clone(),
            now,
        };
        std::thread::Builder::new()
            .name("stopwatch-sound".into())
            .spawn(move || worker.run(load, watch))?;
        Ok(Self {
            state,
            changed,
            revalidate,
            stop,
            seen: 0,
        })
    }

    pub fn changed_fd(&self) -> BorrowedFd<'_> {
        self.changed.as_fd()
    }

    /// The newest publication, once: nothing when it was already taken.
    /// Clears the wake-up, so the owner's wait does not spin on it.
    pub fn take(&mut self) -> Option<SourceState> {
        let _ = self.changed.clear();
        let state = self.peek();
        (state.sequence != self.seen).then(|| {
            self.seen = state.sequence;
            state
        })
    }

    #[must_use]
    pub fn peek(&self) -> SourceState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Ask for a fresh read. Several asks before the worker gets to them are
    /// one read.
    pub fn revalidate(&self) {
        let _ = self.revalidate.wake();
    }
}

impl Drop for SoundSource {
    fn drop(&mut self) {
        self.stop.raise();
    }
}

struct Worker {
    state: Arc<Mutex<SourceState>>,
    changed: Arc<wait::Wake>,
    revalidate: Arc<wait::Wake>,
    stop: Arc<wait::Flag>,
    now: fn() -> Moment,
}

impl Worker {
    /// Replace the published state with one change, briefly locked and
    /// never across a read.
    fn publish(&self, change: impl FnOnce(&mut SourceState)) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            // A number is never handed out twice: an exhausted count stops
            // publishing rather than starting over.
            let Some(sequence) = state.sequence.checked_add(1) else {
                return;
            };
            state.sequence = sequence;
            change(&mut state);
        }
        let _ = self.changed.wake();
    }

    fn pending(&self) {
        let now = (self.now)();
        self.publish(|state| {
            state.pending_since.get_or_insert(now);
        });
    }

    fn failed(&self, reason: String) {
        let now = (self.now)();
        self.publish(|state| {
            state.pending_since = None;
            let since = state.error.as_ref().map_or(now, |(since, _)| *since);
            state.error = Some((since, reason));
        });
    }

    /// Reestablish a missing subscription before loading authoritative
    /// settings. Returns whether a storage or watch failure needs backoff.
    fn refresh(
        &self,
        load: &mut Loader,
        watch: &mut Option<Watcher>,
        paths: &mut Option<wait::Paths>,
        damaged: &mut bool,
    ) -> bool {
        let mut retryable = false;
        // Subscribe before reading, so a change made while the read
        // is under way is still noticed afterwards.
        if paths.is_none() {
            if let Some(subscribe) = watch.as_mut() {
                self.pending();
                match subscribe() {
                    Ok(watched) => {
                        *paths = Some(watched);
                        // Clear damaged on new subscription so missed changes during the outage are
                        // reloaded.
                        *damaged = false;
                    }
                    Err(error) => {
                        retryable = true;
                        self.failed(format!("The sound settings could not be watched: {error}"));
                    }
                }
            }
        }
        if !*damaged {
            self.pending();
            match load() {
                Ok(snapshot) => {
                    let previous = self
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .last_valid
                        .clone();
                    let policy = prepare(&snapshot, previous.as_deref(), (self.now)());
                    if self.stop.is_raised() {
                        return false;
                    }
                    // A watch that could not be made stays reported
                    // beside the sound that was read.
                    self.publish(|state| {
                        state.last_valid = Some(policy);
                        state.pending_since = None;
                        if !retryable {
                            state.error = None;
                        }
                    });
                }
                Err(failure) => {
                    retryable |= failure.retry;
                    *damaged = !failure.retry;
                    self.failed(failure.reason);
                }
            }
        }
        retryable
    }

    fn run(self, mut load: Loader, mut watch: Option<Watcher>) {
        let mut paths: Option<wait::Paths> = None;
        let mut read = true;
        let mut schedule = Schedule::default();
        loop {
            if self.stop.is_raised() {
                return;
            }
            if schedule.due(Instant::now()) {
                read = true;
            }
            if read {
                read = false;
                let retryable =
                    self.refresh(&mut load, &mut watch, &mut paths, &mut schedule.damaged);
                if retryable {
                    schedule.failed(Instant::now());
                } else {
                    schedule.healthy();
                }
            }
            let mut inputs = vec![
                (self.stop.as_fd(), wait::Interest::Readable),
                (self.revalidate.as_fd(), wait::Interest::Readable),
            ];
            if let Some(watched) = &paths {
                inputs.push((watched.as_fd(), wait::Interest::Readable));
            }
            let waited = match schedule.at {
                Some(at) => wait::first_ready(
                    &inputs,
                    &wait::Once::after(at.saturating_duration_since(Instant::now())),
                ),
                None => wait::first_ready(&inputs, &wait::Forever),
            };
            drop(inputs);
            let Ok(ready) = waited else {
                return;
            };
            if self.stop.is_raised() {
                return;
            }
            if wait::ready(&*self.revalidate, wait::Interest::Readable, &wait::Now).unwrap_or(false)
            {
                // An explicit ask reads at once, and tries a broken watch
                // again without waiting out the backoff.
                let _ = self.revalidate.clear();
                read = true;
                schedule.changed();
            }
            if ready == Some(2) {
                if let Some(watched) = paths.as_mut() {
                    // Publish pending before directory re-watch inside take_before_refresh, which
                    // can stall on storage.
                    match watched.take_before_refresh(|| self.pending()) {
                        Ok(true) => {
                            read = true;
                            schedule.changed();
                        }
                        Ok(false) => {}
                        Err(error) => {
                            paths = None;
                            schedule.failed(Instant::now());
                            self.failed(format!(
                                "The sound settings could not be watched: {error}"
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn prepare(
    snapshot: &seeddesk_ui::appearance::Snapshot,
    previous: Option<&Policy>,
    observed_at: Moment,
) -> Arc<Policy> {
    let theme = seeddesk_ui::appearance::theme::Theme::chosen(
        &snapshot.preferences,
        snapshot.theme.as_deref(),
    );
    let home = seeddesk_ui::appearance::theme::repository::bundle_home();
    let sample = match &theme.sounds.countdown {
        seeddesk_ui::appearance::theme::sounds::Sound::Sample { asset, .. } => {
            seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio::for_theme_with_home(
                &theme,
                asset,
                home.as_deref(),
            )
        }
        _ => None,
    };
    let signature = Signature {
        event_sounds: snapshot.preferences.event_sounds,
        countdown: theme.sounds.countdown.clone(),
        sample,
        home,
    };
    let reuse_previous = previous.filter(|previous| {
        previous.signature == signature
            && (previous.sound.is_some()
                || !signature.event_sounds
                || matches!(
                    signature.countdown,
                    seeddesk_ui::appearance::theme::sounds::Sound::Silent
                ))
    });
    let sound = match reuse_previous {
        Some(previous) => previous.sound.clone(),
        None => render(&signature, 0),
    };
    Arc::new(Policy {
        sound,
        signature,
        observed_at,
    })
}

fn render(signature: &Signature, seed: u64) -> Option<Prepared> {
    if !signature.event_sounds {
        return None;
    }
    let options = seeddesk_ui::appearance::theme::sounds::RenderOptions { seed, pan: 0.0 };
    let rendered = match &signature.countdown {
        seeddesk_ui::appearance::theme::sounds::Sound::Sample { asset, .. } => {
            let audio = signature.sample.as_ref()?;
            let decoded = audio.load_decoded(signature.home.as_deref()).ok()?;
            let bank = seeddesk_ui::appearance::theme::sounds::SampleBank::from_entries([(
                asset.clone(),
                decoded,
            )]);
            signature
                .countdown
                .render_with_samples(options, Some(&bank))
                .ok()
                .flatten()?
        }
        _ => signature.countdown.render_with(options).ok().flatten()?,
    };
    let pcm: Vec<u8> = rendered
        .samples
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    Some(Prepared {
        rate: rendered.rate,
        channels: rendered.channels,
        pcm: Arc::from(pcm),
        key: RenderKey {
            signature: signature.clone(),
            seed,
            rate: rendered.rate,
            channels: rendered.channels,
        },
    })
}

/// Single-lane renderer isolated from blocked settings I/O; superseding rings keep only the newest
/// intent without spawning extra workers or queueing jobs.
#[derive(Default)]
struct RingRender {
    lane: OwnedWorkLane<Option<Prepared>>,
    active: Option<(u64, RenderKey)>,
    #[cfg(test)]
    before: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl std::fmt::Debug for RingRender {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RingRender")
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

/// Notification freshness for a wanted ring; an in-flight read is reported as waiting or checking,
/// never as a failure until it finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fresh {
    Waiting,
    Unreadable,
    Checking(Moment),
    Stale(Moment),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Waiting,
    Checking {
        read_at: Moment,
    },
    Stale {
        read_at: Moment,
    },
    /// What was waiting is settled: the ring sounds, or the settings say it
    /// stays quiet.
    Settled,
}

/// Separates wanted-ring intent from active `Clip` playback so a ring waiting on settings can still
/// be cancelled cleanly. One `Clip` plays all rounds so dropping it stops the stream at once.
#[derive(Debug, Default)]
pub struct Alarm {
    playing: Option<Clip>,
    /// What `playing` plays, so a ring the server dropped can be tried again.
    playing_sound: Option<Prepared>,
    /// Ringing without making a noise, which only a test asks for.
    silently: bool,
    /// Last user-facing error message, stored for the window rather than logged so missing-audio
    /// issues reach the user.
    complaint: Option<String>,
    source: Option<SoundSource>,
    unavailable: Option<String>,
    latest: SourceState,
    /// The ring that is wanted, by its number, whether or not it is making a
    /// noise yet.
    intent: Option<u64>,
    rings: u64,
    seed: u64,
    render: RingRender,
    shown: Option<Fresh>,
    notice: Option<Notice>,
    /// When the wanted ring first tried to make its noise, which its retries
    /// stay within.
    sounding_since: Option<Instant>,
    /// The sound of the wanted ring when the server could not play it, and
    /// when to try it again.
    unheard: Option<(Prepared, Instant)>,
    /// Plays nothing and records which rings would have, which only a test
    /// asks for.
    #[cfg(test)]
    quiet: bool,
    #[cfg(test)]
    now_for_test: Option<Instant>,
    #[cfg(test)]
    refused_plays: usize,
    #[cfg(test)]
    played: Vec<u64>,
    #[cfg(test)]
    played_sounds: Vec<Prepared>,
    #[cfg(test)]
    played_streams: Vec<(u32, usize)>,
}

impl std::fmt::Debug for SoundSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SoundSource")
            .field("seen", &self.seen)
            .finish_non_exhaustive()
    }
}

impl Alarm {
    /// 12 rounds (~30 s): long enough to hear from another room, short enough to stop when
    /// unattended.
    pub const ROUNDS: usize = 12;

    /// Retry dead audio servers only within 30 s (~one ring length) so a stale chime never starts
    /// long after expiry.
    const RETRY_WITHIN: Duration = Duration::from_secs(30);
    const RETRY_EVERY: Duration = Duration::from_secs(2);

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.now_for_test {
            return now;
        }
        Instant::now()
    }

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Start reading this session's sound settings, once, for the owner's
    /// whole life. A ring before the first read finishes waits for it.
    pub fn start_source(&mut self) {
        match SoundSource::for_session() {
            Ok(source) => self.source = Some(source),
            Err(error) => {
                self.unavailable = Some(format!("The alarm sound could not be prepared: {error}"));
            }
        }
    }

    pub fn source_fd(&self) -> Option<BorrowedFd<'_>> {
        self.source.as_ref().map(SoundSource::changed_fd)
    }

    pub fn observe(&mut self) {
        if let Some(state) = self.source.as_mut().and_then(SoundSource::take) {
            self.latest = state;
        }
        self.finish_render();
    }

    pub fn ring(&mut self) {
        self.silence();
        // Ring numbers are never reused; an exhausted count rings no more.
        let Some(ring) = self.rings.checked_add(1) else {
            self.complaint = Some("The alarm has rung as often as it can count.".into());
            return;
        };
        self.rings = ring;
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut seed = SEQUENCE.load(std::sync::atomic::Ordering::Relaxed);
        loop {
            let Some(next) = seed.checked_add(1) else {
                self.complaint = Some("The alarm has rung as often as it can count.".into());
                return;
            };
            match SEQUENCE.compare_exchange_weak(
                seed,
                next,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => seed = current,
            }
        }
        self.seed = seed;
        self.intent = Some(ring);
        self.observe();
        if self.latest.error.is_some() {
            if let Some(source) = &self.source {
                // Retry failed settings immediately without blocking the ring; healthy settings
                // rely on file watches rather than re-reading on countdown expiry.
                source.revalidate();
            }
        }
        if self.latest.last_valid.is_none() {
            if let Some(reason) = self.unavailable.clone() {
                self.intent = None;
                self.complaint = Some(reason);
                return;
            }
        }
        // Do not guess a fallback sound on unreadable settings; keep the ring wanted so a later
        // successful read can still sound it.
        self.start_if_ready();
        self.update_notice();
    }

    /// What the notification should say about the sound while a ring is
    /// wanted: nothing beyond the plain note when the settings are fresh.
    fn freshness(&self) -> Option<Fresh> {
        let reading = self.latest.pending_since.is_some();
        let failed = self.latest.error.is_some();
        match &self.latest.last_valid {
            None if reading || !failed => Some(Fresh::Waiting),
            None => Some(Fresh::Unreadable),
            Some(policy) if reading => Some(Fresh::Checking(policy.observed_at)),
            Some(policy) if failed => Some(Fresh::Stale(policy.observed_at)),
            Some(_) => None,
        }
    }

    fn update_notice(&mut self) {
        if self.intent.is_none() {
            return;
        }
        let wanted = self.freshness();
        if wanted == self.shown {
            return;
        }
        self.shown = wanted;
        match wanted {
            Some(Fresh::Unreadable) => {
                if let Some((_, reason)) = &self.latest.error {
                    self.complaint =
                        Some(format!("The sound settings could not be read: {reason}"));
                }
            }
            Some(Fresh::Waiting) => self.notice = Some(Notice::Waiting),
            Some(Fresh::Checking(read_at)) => self.notice = Some(Notice::Checking { read_at }),
            Some(Fresh::Stale(read_at)) => self.notice = Some(Notice::Stale { read_at }),
            None => self.notice = Some(Notice::Settled),
        }
    }

    fn start_if_ready(&mut self) {
        let Some(ring) = self.intent else {
            return;
        };
        if self.playing.is_some() || self.silently {
            return;
        }
        if let Some((prepared, due)) = &self.unheard {
            if self.now() >= *due {
                let prepared = prepared.clone();
                self.play(ring, &prepared);
            }
            return;
        }
        let Some(policy) = self.latest.last_valid.clone() else {
            return;
        };
        match &policy.sound {
            Some(prepared) => {
                let mut key = prepared.key.clone();
                key.seed = self.seed;
                let seed_independent = reusable_across_seeds(&key.signature.countdown);
                if prepared.key == key || seed_independent {
                    // Legacy sounds ignore RenderOptions. Their samples may
                    // be shared across seeds, but the receipt keeps this seed.
                    let mut prepared = prepared.clone();
                    prepared.key = key;
                    self.play(ring, &prepared);
                } else if !self.render.lane.work.is_busy() {
                    self.start_render(ring, key);
                }
            }
            None => {
                self.intent = None;
                if self.shown.take().is_some() {
                    self.notice = Some(Notice::Settled);
                }
            }
        }
    }

    fn start_render(&mut self, ring: u64, key: RenderKey) {
        let Some(source) = &self.source else {
            self.intent = None;
            self.complaint = Some("The alarm sound could not be prepared: no sound worker.".into());
            return;
        };
        let changed = source.changed.clone();
        self.render.lane.wake_with(Arc::new(move || {
            let _ = changed.wake();
        }));
        self.render.active = Some((ring, key.clone()));
        #[cfg(test)]
        let before = self.render.before.clone();
        self.render.lane.start(false, move || {
            #[cfg(test)]
            if let Some(before) = before {
                before(key.seed);
            }
            let prepared = render(&key.signature, key.seed)?;
            // Stream layout is part of the receipt, not inferred again on
            // the actor or silently borrowed from a prior mono sound.
            (prepared.key == key).then_some(prepared)
        });
    }

    fn finish_render(&mut self) {
        let Some(received) = self.render.lane.work.try_receive() else {
            return;
        };
        let current = self.render.active.take().filter(|(ring, key)| {
            self.intent == Some(*ring)
                && self.playing.is_none()
                && !self.silently
                && self.seed == key.seed
                && self.latest.last_valid.as_ref().is_some_and(|policy| {
                    policy.signature == key.signature
                        && policy.sound.as_ref().is_some_and(|prepared| {
                            prepared.rate == key.rate && prepared.channels == key.channels
                        })
                })
        });
        let prepared = match received.reply {
            WorkerReply::Answer(prepared) => prepared,
            WorkerReply::Disconnected => None,
        };
        let success = current.is_some() && prepared.is_some();
        self.render
            .lane
            .work
            .accept(
                &received.token,
                if success {
                    Completion::Succeeded
                } else {
                    Completion::Failed
                },
            )
            .expect("the delivered sound render owns its completion");
        if let Some((ring, key)) = current {
            if let Some(prepared) = prepared.filter(|prepared| prepared.key == key) {
                self.play(ring, &prepared);
            } else {
                self.intent = None;
                self.complaint = Some("The alarm sound could not be prepared.".into());
            }
        }
    }

    fn play(&mut self, ring: u64, prepared: &Prepared) {
        let stream = stream_for_channels(prepared.rate, prepared.channels);
        let now = self.now();
        let since = *self.sounding_since.get_or_insert(now);
        // A retry plays only what is left of the ring's usual length.
        let rounds = if self.unheard.is_some() {
            let left = Self::RETRY_WITHIN.saturating_sub(now.saturating_duration_since(since));
            ((Self::ROUNDS as u128 * left.as_millis()).div_ceil(Self::RETRY_WITHIN.as_millis())
                as usize)
                .max(1)
        } else {
            Self::ROUNDS
        };
        #[cfg(test)]
        if self.quiet {
            if self.refused_plays > 0 {
                self.refused_plays -= 1;
                self.try_again_later(
                    prepared,
                    format!("The countdown could not be sounded: {}", "no sound server"),
                );
                return;
            }
            let _ = rounds;
            self.unheard = None;
            self.played.push(ring);
            self.played_sounds.push(prepared.clone());
            self.played_streams
                .push((stream.rate, stream.frame_bytes()));
            self.silently = true;
            return;
        }
        let _ = ring;
        let setup = Setup {
            name: "stopwatch",
            socket: sound::socket_path(),
            client: CLIENT,
            stream,
            listen: LISTEN,
        };
        match Clip::play(setup, prepared.pcm.clone(), rounds) {
            Ok(clip) => {
                self.unheard = None;
                self.playing = Some(clip);
                self.playing_sound = Some(prepared.clone());
            }
            Err(error) => self.try_again_later(
                prepared,
                format!("The countdown could not be sounded: {error}"),
            ),
        }
    }

    fn try_again_later(&mut self, prepared: &Prepared, reason: String) {
        self.complaint = Some(reason);
        let now = self.now();
        let since = *self.sounding_since.get_or_insert(now);
        let due = now + Self::RETRY_EVERY;
        if due <= since + Self::RETRY_WITHIN {
            self.unheard = Some((prepared.clone(), due));
        } else {
            self.unheard = None;
            self.intent = None;
            self.shown = None;
        }
    }

    /// Apply updated settings to a waiting or active ring (starting a waiting one or stopping a
    /// newly muted one); enabling sounds never starts a ring on its own.
    fn follow_source(&mut self) {
        self.observe();
        let quiet = self
            .latest
            .last_valid
            .as_ref()
            .is_some_and(|policy| policy.sound.is_none());
        if quiet
            && self.intent.is_some()
            && (self.playing.is_some() || self.silently || self.unheard.is_some())
        {
            self.playing = None;
            self.playing_sound = None;
            self.unheard = None;
            self.silently = false;
            self.intent = None;
            self.shown = None;
        }
        self.start_if_ready();
        self.update_notice();
    }

    /// Advances ringing state and reports completion or failure once; called every event-loop pass
    /// so it stays cheap when idle.
    pub fn keep_ringing(&mut self) -> bool {
        if let Some(playing) = &self.playing {
            if playing.is_playing() {
                self.follow_source();
                return self.is_ringing();
            }
            let failure = playing.take_failure();
            let sound = self.playing_sound.take();
            self.playing = None;
            match (failure, sound) {
                (Some(failure), Some(prepared)) => {
                    self.try_again_later(&prepared, complaint(&failure))
                }
                (failure, _) => {
                    if let Some(failure) = failure {
                        self.complaint = Some(complaint(&failure));
                    }
                    self.intent = None;
                    self.shown = None;
                }
            }
        }
        self.follow_source();
        self.is_ringing()
    }

    /// Test-only ring that exercises alarm state transitions silently so test gates emit no audio.
    #[cfg(test)]
    pub fn ring_silently(&mut self) {
        self.silence();
        self.silently = true;
    }

    /// Stop at once, whatever round it was on, and stop wanting the ring:
    /// a sound that becomes ready later cannot bring it back.
    pub fn silence(&mut self) {
        self.playing = None;
        self.playing_sound = None;
        self.silently = false;
        self.intent = None;
        self.shown = None;
        self.notice = None;
        self.sounding_since = None;
        self.unheard = None;
    }

    #[must_use]
    pub const fn is_ringing(&self) -> bool {
        self.intent.is_some() || self.playing.is_some() || self.silently
    }

    /// True only when the 1 s playback/retry poll is needed; rings waiting on settings wake via the
    /// sound worker fd instead.
    #[must_use]
    pub const fn needs_playback_poll(&self) -> bool {
        self.playing.is_some() || self.silently || self.unheard.is_some()
    }

    pub fn take_complaint(&mut self) -> Option<String> {
        self.complaint.take()
    }

    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notice.take()
    }

    #[cfg(test)]
    pub(crate) fn played_for_test(&self) -> &[u64] {
        &self.played
    }

    #[cfg(test)]
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.shown == Some(Fresh::Waiting)
    }
}

fn complaint(failure: &std::io::Error) -> String {
    match failure.kind() {
        // No socket where the session's server should be, or nobody listening
        // on it: a session with nothing to play sounds through.
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            "This session has nothing to play sounds with, so the countdown finished quietly."
                .to_owned()
        }
        _ => format!("The countdown could not be sounded: {failure}"),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::{Alarm, Failure, Loader, Moment, SoundSource, SourceState};
    use seeddesk_ui::appearance::Snapshot;
    use seeddesk_wait as wait;
    use std::sync::mpsc;

    pub(crate) type Answer = mpsc::Sender<Result<Snapshot, Failure>>;

    pub(crate) fn barrier() -> (Loader, mpsc::Receiver<()>, Answer) {
        let (started, entered) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        let loader: Loader = Box::new(move || {
            let _ = started.send(());
            answers.recv().unwrap_or_else(|_| {
                Err(Failure {
                    reason: "The test ended.".into(),
                    retry: false,
                })
            })
        });
        (loader, entered, answer)
    }

    pub(crate) fn zero() -> Moment {
        0
    }

    pub(crate) fn source(load: Loader) -> SoundSource {
        SoundSource::start(load, None, zero).expect("a sound worker")
    }

    pub(crate) fn alarm(load: Loader) -> Alarm {
        Alarm {
            source: Some(source(load)),
            quiet: true,
            ..Alarm::default()
        }
    }

    /// The worker's state once `done` holds, waiting on the worker's own
    /// wake-up rather than on any clock.
    pub(crate) fn until(source: &SoundSource, done: impl Fn(&SourceState) -> bool) -> SourceState {
        loop {
            let _ = source.changed.clear();
            let state = source.peek();
            if done(&state) {
                return state;
            }
            wait::ready(
                source.changed_fd(),
                wait::Interest::Readable,
                &wait::Forever,
            )
            .expect("the worker's wake-up");
        }
    }

    pub(crate) fn settled(alarm: &Alarm, done: impl Fn(&SourceState) -> bool) -> SourceState {
        until(alarm.source.as_ref().expect("a sound worker"), done)
    }

    pub(crate) fn sounds(on: bool) -> Snapshot {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.event_sounds = on;
        snapshot
    }

    pub(crate) fn permanent_failure(reason: &str) -> Result<Snapshot, Failure> {
        Err(Failure {
            reason: reason.into(),
            retry: false,
        })
    }

    pub(crate) struct ControlledAlarm {
        pub alarm: Alarm,
        pub entered: mpsc::Receiver<()>,
        pub answer: Answer,
    }

    impl ControlledAlarm {
        #[track_caller]
        pub(crate) fn blocked() -> Self {
            let (load, entered, answer) = barrier();
            let alarm = alarm(load);
            entered.recv().expect("initial sound read started");
            Self {
                alarm,
                entered,
                answer,
            }
        }

        #[track_caller]
        pub(crate) fn ready(snapshot: Snapshot) -> Self {
            let controlled = Self::blocked();
            controlled.answer.send(Ok(snapshot)).unwrap();
            settled(&controlled.alarm, |state| state.last_valid.is_some());
            controlled
        }

        #[track_caller]
        pub(crate) fn begin_revalidate(&self) {
            self.alarm.source.as_ref().unwrap().revalidate();
            self.entered.recv().expect("revalidation read started");
        }

        #[track_caller]
        pub(crate) fn revalidate_with(
            &self,
            result: Result<Snapshot, Failure>,
            done: impl Fn(&SourceState) -> bool,
        ) -> SourceState {
            self.begin_revalidate();
            self.answer.send(result).unwrap();
            settled(&self.alarm, done)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        barrier, permanent_failure, settled, sounds, source, until, ControlledAlarm,
    };
    use super::{
        chime, complaint, prepare, retry_after, Alarm, Failure, Notice, PEAK, RATE, ROUND_SECONDS,
        STREAM,
    };
    use crate::fixture::AppearanceGuard;
    use std::io::{Error, ErrorKind};
    use std::sync::Arc;

    fn themed_snapshot() -> seeddesk_ui::appearance::Snapshot {
        use seeddesk_ui::appearance::theme::{Published, ThemeName};
        let mut snapshot = sounds(true);
        snapshot.preferences.theme = ThemeName::new("paper").unwrap();
        snapshot.theme = Some(Arc::new(Published::of(&snapshot.preferences)));
        snapshot
    }

    fn wait_for_audio(alarm: &mut Alarm, done: impl Fn(&Alarm) -> bool) {
        alarm.keep_ringing();
        while !done(alarm) {
            seeddesk_wait::ready(
                alarm.source_fd().unwrap(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            )
            .unwrap();
            alarm.keep_ringing();
        }
    }

    fn hold_render(
        alarm: &mut Alarm,
    ) -> (std::sync::mpsc::Receiver<u64>, std::sync::mpsc::Sender<()>) {
        let (entered, arrived) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let held = std::sync::Mutex::new(held);
        alarm.render.before = Some(Arc::new(move |seed| {
            entered.send(seed).unwrap();
            held.lock().unwrap().recv().unwrap();
        }));
        (arrived, release)
    }

    #[test]
    fn actual_rings_keep_their_seed_stereo_layout_and_unchanged_policy_samples() {
        let snapshot = themed_snapshot();
        let mut controlled = ControlledAlarm::ready(snapshot.clone());
        let alarm = &mut controlled.alarm;
        alarm.ring();
        wait_for_audio(alarm, |alarm| alarm.played.len() == 1);
        let first = alarm.played_sounds[0].clone();
        let cached = alarm
            .latest
            .last_valid
            .as_ref()
            .unwrap()
            .sound
            .as_ref()
            .unwrap()
            .pcm
            .clone();

        let mut unchanged = snapshot;
        unchanged.preferences.reduced_motion = true;
        let sequence = controlled.alarm.latest.sequence;
        controlled.revalidate_with(Ok(unchanged), |state| {
            state.pending_since.is_none() && state.sequence > sequence
        });
        let alarm = &mut controlled.alarm;
        alarm.observe();
        assert!(Arc::ptr_eq(
            &cached,
            &alarm
                .latest
                .last_valid
                .as_ref()
                .unwrap()
                .sound
                .as_ref()
                .unwrap()
                .pcm
        ));
        alarm.ring();
        wait_for_audio(alarm, |alarm| alarm.played.len() == 2);
        let second = &alarm.played_sounds[1];
        assert!(second.key.seed > first.key.seed);
        assert_ne!(
            first.pcm, second.pcm,
            "production rings use distinct variations"
        );
        for (prepared, stream) in alarm.played_sounds.iter().zip(&alarm.played_streams) {
            let expected = super::render(&prepared.key.signature, prepared.key.seed).unwrap();
            assert_eq!(
                prepared.pcm, expected.pcm,
                "the original ring seed reaches the renderer"
            );
            assert_eq!(prepared.channels, 2);
            assert_eq!(*stream, (prepared.rate, 4));
        }
    }

    #[test]
    fn a_ring_the_sound_server_refuses_is_tried_again_while_it_would_still_be_sounding() {
        use std::time::{Duration, Instant};
        let mut controlled = ControlledAlarm::ready(sounds(true));
        let alarm = &mut controlled.alarm;
        let start = Instant::now();
        alarm.now_for_test = Some(start);
        alarm.refused_plays = 2;
        alarm.ring();
        wait_for_audio(alarm, |alarm| alarm.unheard.is_some());
        assert!(alarm
            .take_complaint()
            .is_some_and(|reason| reason.contains("could not be sounded")));
        assert!(alarm.is_ringing(), "the ring is still wanted");
        assert!(alarm.needs_playback_poll(), "the owner looks again soon");
        alarm.now_for_test = Some(start + Duration::from_secs(1));
        alarm.keep_ringing();
        assert!(alarm.played.is_empty(), "not before the next try is due");
        alarm.now_for_test = Some(start + Duration::from_secs(2));
        alarm.keep_ringing();
        assert!(alarm.played.is_empty(), "the server refused again");
        alarm.now_for_test = Some(start + Duration::from_secs(4));
        alarm.keep_ringing();
        assert_eq!(
            alarm.played.len(),
            1,
            "the server is back and the ring sounds"
        );
        assert!(alarm.unheard.is_none());

        alarm.silence();
        alarm.refused_plays = usize::MAX;
        alarm.now_for_test = Some(start + Duration::from_secs(100));
        alarm.ring();
        wait_for_audio(alarm, |alarm| alarm.unheard.is_some());
        let mut now = start + Duration::from_secs(100);
        while alarm.is_ringing() {
            now += Duration::from_secs(1);
            assert!(now <= start + Duration::from_secs(131), "the retries end");
            alarm.now_for_test = Some(now);
            alarm.keep_ringing();
        }
        assert!(now >= start + Duration::from_secs(128));
        assert!(!alarm.needs_playback_poll());
        assert_eq!(alarm.played.len(), 1, "nothing played late");

        alarm.refused_plays = 1;
        alarm.ring();
        wait_for_audio(alarm, |alarm| alarm.unheard.is_some());
        alarm.silence();
        alarm.now_for_test = Some(now + Duration::from_secs(10));
        assert!(!alarm.keep_ringing());
        assert_eq!(alarm.played.len(), 1);
    }

    #[test]
    fn a_blocked_settings_read_does_not_block_a_new_seed_from_the_last_valid_policy() {
        let mut controlled = ControlledAlarm::ready(themed_snapshot());
        controlled.alarm.ring();
        wait_for_audio(&mut controlled.alarm, |alarm| alarm.played.len() == 1);
        controlled.alarm.silence();
        let (rendering, release) = hold_render(&mut controlled.alarm);
        controlled.begin_revalidate(); // Leave the loader blocked until the ring plays.
        controlled.alarm.ring();
        let seed = rendering.recv().unwrap();
        assert_eq!(seed, controlled.alarm.seed);
        assert!(controlled.alarm.latest.pending_since.is_some());
        release.send(()).unwrap();
        wait_for_audio(&mut controlled.alarm, |alarm| alarm.played.len() == 2);
        assert_eq!(controlled.alarm.played_sounds[1].key.seed, seed);
        assert!(
            controlled.alarm.latest.pending_since.is_some(),
            "the settings read is still blocked"
        );
        assert_eq!(
            controlled.alarm.take_notice(),
            Some(Notice::Checking { read_at: 0 })
        );
        controlled.answer.send(Ok(sounds(false))).unwrap();
        settled(&controlled.alarm, |state| {
            state
                .last_valid
                .as_ref()
                .is_some_and(|policy| policy.sound.is_none())
        });
        assert!(
            !controlled.alarm.keep_ringing(),
            "the later disable still stops the ring"
        );
    }

    #[test]
    fn an_old_render_cannot_restart_a_ring_that_already_started_another_valid_sound() {
        let enhanced = themed_snapshot();
        let mut controlled = ControlledAlarm::ready(enhanced.clone());
        controlled.alarm.ring();
        wait_for_audio(&mut controlled.alarm, |alarm| alarm.played.len() == 1);

        let (rendering, release) = hold_render(&mut controlled.alarm);
        controlled.alarm.ring();
        let seed = rendering.recv().unwrap();
        let ring = controlled.alarm.intent;
        let sequence = controlled.alarm.latest.sequence;
        controlled.revalidate_with(Ok(sounds(true)), |state| {
            state.pending_since.is_none() && state.sequence > sequence
        });
        controlled.alarm.keep_ringing();
        assert_eq!(
            controlled.alarm.played.len(),
            2,
            "the legacy sound starts without waiting for the old render"
        );
        assert_eq!(controlled.alarm.intent, ring);
        let playing = controlled.alarm.played_sounds[1].clone();
        assert_eq!(playing.channels, 1);
        assert_eq!(playing.key.seed, seed);

        let sequence = controlled.alarm.latest.sequence;
        controlled.revalidate_with(Ok(enhanced), |state| {
            state.pending_since.is_none() && state.sequence > sequence
        });
        let alarm = &mut controlled.alarm;
        alarm.keep_ringing();
        assert_eq!(
            alarm.played.len(),
            2,
            "enabled settings changes keep the playing clip"
        );
        release.send(()).unwrap();
        assert!(alarm
            .render
            .lane
            .work
            .wait_for_reply(std::time::Duration::MAX));
        assert!(alarm.keep_ringing());
        assert_eq!(
            alarm.played.len(),
            2,
            "the old matching recipe cannot restart playback"
        );
        assert!(Arc::ptr_eq(&playing.pcm, &alarm.played_sounds[1].pcm));
        assert!(alarm.silently);
        assert!(
            !alarm.render.lane.work.is_busy(),
            "the stale completion was consumed"
        );
    }

    #[test]
    fn a_late_seed_cannot_play_after_cancellation_or_replace_the_newest_ring() {
        for replace in [false, true] {
            let mut controlled = ControlledAlarm::ready(themed_snapshot());
            let alarm = &mut controlled.alarm;
            // Ensure a subsequent seed needs a render even if this process's
            // first ring reused the policy's prepared seed-zero samples.
            alarm.ring();
            wait_for_audio(alarm, |alarm| alarm.played.len() == 1);
            let (rendering, release) = hold_render(alarm);
            alarm.ring();
            let old = rendering.recv().unwrap();
            if replace {
                alarm.ring();
                assert!(alarm.seed > old);
                assert_eq!(
                    rendering.try_recv(),
                    Err(std::sync::mpsc::TryRecvError::Empty),
                    "only one render worker"
                );
            } else {
                alarm.silence();
            }
            release.send(()).unwrap();
            if replace {
                // Consume the stale reply; only then may the newest intent
                // start its one render, without a queued intermediate job.
                assert!(alarm
                    .render
                    .lane
                    .work
                    .wait_for_reply(std::time::Duration::MAX));
                alarm.keep_ringing();
                let newest = rendering.recv().unwrap();
                assert_eq!(newest, alarm.seed);
                assert_eq!(alarm.played.len(), 1, "the stale seed never plays");
                release.send(()).unwrap();
                wait_for_audio(alarm, |alarm| alarm.played.len() == 2);
                assert_eq!(alarm.played_sounds[1].key.seed, newest);
            } else {
                wait_for_audio(alarm, |alarm| !alarm.render.lane.work.is_busy());
                assert!(!alarm.is_ringing());
                assert_eq!(alarm.played.len(), 1, "cancellation cannot be revived");
            }
        }
    }

    #[test]
    fn a_retry_timer_alone_does_not_invalidate_damaged_content() {
        use super::Schedule;
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut schedule = Schedule {
            damaged: true,
            ..Schedule::default()
        };
        // The watch could not be made either: it alone owns the retry.
        schedule.failed(start);
        assert!(!schedule.due(start));
        assert!(schedule.due(start + Duration::from_millis(200)));
        assert!(schedule.damaged, "a due retry never reads damaged content");
        schedule.failed(start + Duration::from_millis(200));
        assert!(!schedule.due(start + Duration::from_millis(599)));
        assert!(schedule.due(start + Duration::from_millis(600)));
        assert!(schedule.damaged);
        // Without a retryable failure the timer is retired. The worker
        // separately invalidates content when a subscription is rebuilt.
        schedule.healthy();
        assert!(!schedule.due(start + Duration::from_secs(3_600)));
        schedule.changed();
        assert!(!schedule.damaged);
    }

    #[test]
    fn a_rebuilt_watch_reads_a_repair_made_while_unwatched() {
        use super::{Loader, Schedule, SourceState, Watcher, Worker};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        let directory = crate::store::scratch_directory("sound-watch-outage");
        std::fs::create_dir_all(&directory).unwrap();
        let store = seeddesk_ui::appearance::Store::new(directory);
        seeddesk_atomic_file::write(store.path(), b"damaged").unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let reading = reads.clone();
        let input = store.clone();
        let mut load: Loader = Box::new(move || {
            reading.fetch_add(1, Ordering::Relaxed);
            input.load_classified().map_err(|error| Failure {
                retry: matches!(error, seeddesk_ui::appearance::LoadError::Retryable(_)),
                reason: error.message(),
            })
        });
        let attempts = Arc::new(AtomicUsize::new(0));
        let subscribing = attempts.clone();
        let watched = store.clone();
        let mut watch: Option<Watcher> = Some(Box::new(move || {
            if subscribing.fetch_add(1, Ordering::Relaxed) < 2 {
                Err(Error::other("watch unavailable"))
            } else {
                seeddesk_wait::Paths::new([watched.path(), watched.theme_path()])
            }
        }));
        let state = Arc::new(Mutex::new(SourceState::default()));
        let worker = Worker {
            state: state.clone(),
            changed: Arc::new(seeddesk_wait::Wake::new().unwrap()),
            revalidate: Arc::new(seeddesk_wait::Wake::new().unwrap()),
            stop: Arc::new(seeddesk_wait::Flag::new().unwrap()),
            now: super::test_support::zero,
        };
        let mut paths = None;
        let mut schedule = Schedule::default();
        let start = Instant::now();
        assert!(worker.refresh(&mut load, &mut watch, &mut paths, &mut schedule.damaged));
        assert!(schedule.damaged);
        assert!(paths.is_none());
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        schedule.failed(start);

        // The file is repaired while no subscription exists. There will be
        // no old event for the eventual fresh subscription to replay.
        seeddesk_atomic_file::write(store.path(), serde_json::to_vec(&sounds(true)).unwrap())
            .unwrap();
        assert!(schedule.due(start + Duration::from_millis(200)));
        assert!(worker.refresh(&mut load, &mut watch, &mut paths, &mut schedule.damaged));
        assert!(paths.is_none());
        assert!(schedule.damaged);
        assert_eq!(
            reads.load(Ordering::Relaxed),
            1,
            "failed reconnect keeps permanent damage dormant"
        );
        schedule.failed(start + Duration::from_millis(200));

        assert!(!schedule.due(start + Duration::from_millis(599)));
        assert!(schedule.due(start + Duration::from_millis(600)));
        assert!(!worker.refresh(&mut load, &mut watch, &mut paths, &mut schedule.damaged));
        assert_eq!(attempts.load(Ordering::Relaxed), 3);
        assert_eq!(
            reads.load(Ordering::Relaxed),
            2,
            "reconstruction resynchronizes authoritative content"
        );
        assert!(!schedule.damaged);
        assert!(
            !paths.as_mut().unwrap().take().unwrap(),
            "fresh watch has no repair event"
        );
        let ready = state.lock().unwrap().clone();
        assert!(ready.last_valid.unwrap().sound.is_some());
        assert!(ready.pending_since.is_none());
        assert!(ready.error.is_none());
        schedule.healthy();
        assert!(!schedule.due(start + Duration::from_secs(3_600)));

        // Permanent damage under that intact watch stays event driven: a
        // successful reconstruction is an invalidation, not a new poll.
        seeddesk_atomic_file::write(store.path(), b"damaged again").unwrap();
        assert!(paths.as_mut().unwrap().take().unwrap());
        schedule.changed();
        assert!(!worker.refresh(&mut load, &mut watch, &mut paths, &mut schedule.damaged));
        assert!(schedule.damaged);
        schedule.healthy();
        assert!(!schedule.due(start + Duration::from_secs(7_200)));
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        assert_eq!(attempts.load(Ordering::Relaxed), 3, "intact watch was kept");
    }

    #[test]
    fn failures_back_off_from_a_fifth_of_a_second_to_a_minute() {
        let schedule: Vec<u128> = (1..=11).map(|n| retry_after(n).as_millis()).collect();
        assert_eq!(
            schedule,
            [200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 51_200, 60_000, 60_000]
        );
        let mut at = 0;
        let within_a_minute = schedule
            .iter()
            .take_while(|delay| {
                at += **delay;
                at <= 60_000
            })
            .count();
        assert_eq!(within_a_minute, 8, "then about one retry a minute");
    }

    #[test]
    fn a_read_says_it_is_pending_before_it_starts_and_a_failure_keeps_the_last_sound() {
        let (load, entered, answer) = barrier();
        let worker = source(load);
        entered.recv().unwrap();
        let state = until(&worker, |state| state.pending_since.is_some());
        assert!(
            state.last_valid.is_none(),
            "nothing valid has been read yet"
        );
        assert!(state.error.is_none(), "a read under way is not a failure");
        answer.send(Ok(sounds(true))).unwrap();
        let state = until(&worker, |state| state.last_valid.is_some());
        let first = state.last_valid.unwrap();
        assert!(first.sound.is_some());
        assert!(state.pending_since.is_none());

        worker.revalidate();
        entered.recv().unwrap();
        let state = until(&worker, |state| state.pending_since.is_some());
        assert!(
            Arc::ptr_eq(state.last_valid.as_ref().unwrap(), &first),
            "a read under way keeps the last sound"
        );
        answer.send(permanent_failure("unreadable")).unwrap();
        let state = until(&worker, |state| state.error.is_some());
        assert!(Arc::ptr_eq(state.last_valid.as_ref().unwrap(), &first));
        assert_eq!(state.error.unwrap().1, "unreadable");
        assert!(state.pending_since.is_none());
    }

    #[test]
    fn a_ring_before_the_first_read_waits_quietly_and_sounds_only_while_still_wanted() {
        for case in ["sounds", "silenced", "replaced"] {
            let mut controlled = ControlledAlarm::blocked();
            let alarm = &mut controlled.alarm;
            alarm.ring();
            assert!(alarm.is_ringing(), "{case}: the ring is wanted");
            assert!(alarm.waiting());
            assert!(
                !alarm.needs_playback_poll(),
                "{case}: waiting needs no beat"
            );
            assert!(alarm.take_complaint().is_none(), "waiting is not a failure");
            match case {
                "silenced" => alarm.silence(),
                "replaced" => alarm.ring(),
                _ => {}
            }
            controlled.answer.send(Ok(sounds(true))).unwrap();
            settled(alarm, |state| state.last_valid.is_some());
            alarm.keep_ringing();
            match case {
                "sounds" => {
                    assert_eq!(alarm.played, [1]);
                    assert_eq!(alarm.take_notice(), Some(Notice::Settled));
                    assert!(alarm.needs_playback_poll());
                }
                "silenced" => {
                    assert!(alarm.played.is_empty(), "a late sound revives nothing");
                    assert!(!alarm.is_ringing());
                }
                _ => assert_eq!(alarm.played, [2], "only the newest ring sounds"),
            }
        }
    }

    #[test]
    fn an_unreadable_setting_is_never_taken_for_the_original_sound() {
        let mut controlled = ControlledAlarm::blocked();
        controlled
            .answer
            .send(permanent_failure(
                "Appearance preferences could not be read: stalled",
            ))
            .unwrap();
        settled(&controlled.alarm, |state| state.error.is_some());
        controlled.alarm.ring();
        assert!(
            controlled.alarm.played.is_empty(),
            "no guessed Original sound"
        );
        let reason = controlled.alarm.take_complaint().unwrap();
        assert!(reason.contains("could not be read: stalled"), "{reason}");
        assert!(controlled.alarm.is_ringing(), "the ring stays wanted");
        controlled.entered.recv().unwrap();
        controlled.answer.send(Ok(sounds(true))).unwrap();
        settled(&controlled.alarm, |state| state.last_valid.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(controlled.alarm.played, [1]);
        assert_eq!(controlled.alarm.take_notice(), Some(Notice::Settled));
    }

    #[test]
    fn a_disable_seen_while_ringing_stops_it_and_turning_sounds_on_revives_nothing() {
        let mut controlled = ControlledAlarm::ready(sounds(true));
        controlled.alarm.ring();
        assert_eq!(controlled.alarm.played, [1], "a ready sound plays at once");
        assert!(!controlled.alarm.waiting());
        controlled.revalidate_with(Ok(sounds(false)), |state| {
            state
                .last_valid
                .as_ref()
                .is_some_and(|policy| policy.sound.is_none())
        });
        assert!(
            !controlled.alarm.keep_ringing(),
            "an observed disable stops the ring"
        );
        controlled.revalidate_with(Ok(sounds(true)), |state| {
            state
                .last_valid
                .as_ref()
                .is_some_and(|policy| policy.sound.is_some())
        });
        assert!(
            !controlled.alarm.keep_ringing(),
            "turning sounds on starts no ring"
        );
        assert_eq!(controlled.alarm.played, [1]);
        controlled.revalidate_with(Ok(sounds(false)), |state| {
            state
                .last_valid
                .as_ref()
                .is_some_and(|policy| policy.sound.is_none())
        });
        controlled.alarm.ring();
        assert!(!controlled.alarm.is_ringing());
        assert_eq!(controlled.alarm.played, [1]);
    }

    #[test]
    fn a_ring_after_a_failed_check_plays_the_last_sound_at_once_and_says_when_it_was_read() {
        let mut controlled = ControlledAlarm::ready(sounds(true));
        controlled.revalidate_with(permanent_failure("stalled"), |state| state.error.is_some());
        let alarm = &mut controlled.alarm;
        alarm.ring();
        assert_eq!(alarm.played, [1], "no wait for the failed check");
        assert_eq!(alarm.take_notice(), Some(Notice::Stale { read_at: 0 }));
        assert!(alarm.take_complaint().is_none(), "the sound itself is fine");
    }

    #[test]
    fn damaged_settings_are_read_again_when_their_file_changes() {
        use super::test_support::zero;
        use super::{wait, SoundSource};
        let directory = crate::store::scratch_directory("sound-damaged-then-replaced");
        std::fs::create_dir_all(&directory).unwrap();
        let settings = directory.join("preferences.json");
        let watched = settings.clone();
        let (load, entered, answer) = barrier();
        let worker = SoundSource::start(
            load,
            Some(Box::new(move || wait::Paths::new([watched.clone()]))),
            zero,
        )
        .unwrap();
        entered.recv().unwrap();
        answer.send(permanent_failure("damaged")).unwrap();
        until(&worker, |state| state.error.is_some());
        seeddesk_atomic_file::write(&settings, b"{}").unwrap();
        entered.recv().unwrap();
        answer.send(Ok(sounds(true))).unwrap();
        let state = until(&worker, |state| state.last_valid.is_some());
        assert!(state.error.is_none());
        assert!(state.last_valid.unwrap().sound.is_some());
    }

    #[test]
    fn a_ring_on_the_last_sound_says_while_its_settings_are_checked_or_could_not_be() {
        let mut controlled = ControlledAlarm::ready(sounds(true));
        controlled.alarm.ring();
        assert_eq!(controlled.alarm.played, [1]);
        assert_eq!(
            controlled.alarm.take_notice(),
            None,
            "fresh settings add nothing"
        );

        controlled.begin_revalidate();
        settled(&controlled.alarm, |state| state.pending_since.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(
            controlled.alarm.take_notice(),
            Some(Notice::Checking { read_at: 0 }),
            "a check under way is said, and not as a failure"
        );
        controlled
            .answer
            .send(permanent_failure("stalled"))
            .unwrap();
        settled(&controlled.alarm, |state| state.error.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(
            controlled.alarm.take_notice(),
            Some(Notice::Stale { read_at: 0 })
        );
        assert!(
            controlled.alarm.take_complaint().is_none(),
            "a failed check is not a failed sound"
        );

        controlled.begin_revalidate();
        settled(&controlled.alarm, |state| state.pending_since.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(
            controlled.alarm.take_notice(),
            Some(Notice::Checking { read_at: 0 }),
            "a read under way after a failure is said as a read, not a failure"
        );
        controlled.answer.send(Ok(sounds(true))).unwrap();
        settled(&controlled.alarm, |state| {
            state.error.is_none() && state.pending_since.is_none()
        });
        controlled.alarm.keep_ringing();
        assert_eq!(controlled.alarm.take_notice(), Some(Notice::Settled));
        assert_eq!(controlled.alarm.played, [1], "the ring went on throughout");
    }

    #[test]
    fn a_waiting_ring_says_when_its_settings_could_not_be_read_and_settles_once_they_are() {
        let mut controlled = ControlledAlarm::blocked();
        controlled.alarm.ring();
        assert_eq!(controlled.alarm.take_notice(), Some(Notice::Waiting));
        controlled
            .answer
            .send(permanent_failure("stalled"))
            .unwrap();
        settled(&controlled.alarm, |state| state.error.is_some());
        assert!(controlled.alarm.keep_ringing(), "the ring stays wanted");
        let reason = controlled
            .alarm
            .take_complaint()
            .expect("the failure is said");
        assert!(reason.contains("could not be read: stalled"), "{reason}");
        assert!(controlled.alarm.played.is_empty());

        controlled.begin_revalidate();
        settled(&controlled.alarm, |state| state.pending_since.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(
            controlled.alarm.take_notice(),
            Some(Notice::Waiting),
            "a read under way is waiting again, not failed"
        );
        controlled.answer.send(Ok(sounds(true))).unwrap();
        settled(&controlled.alarm, |state| state.last_valid.is_some());
        controlled.alarm.keep_ringing();
        assert_eq!(controlled.alarm.played, [1]);
        assert_eq!(controlled.alarm.take_notice(), Some(Notice::Settled));
        assert!(controlled.alarm.take_complaint().is_none());
    }

    #[test]
    fn a_change_that_keeps_the_sound_keeps_its_samples() {
        let first = prepare(&sounds(true), None, 0);
        assert_eq!(
            &*first.sound.as_ref().unwrap().pcm,
            &super::original_chime()[..],
            "Original keeps its chime"
        );
        let mut other = sounds(true);
        other.preferences.reduced_motion = true;
        let second = prepare(&other, Some(&first), 1);
        assert!(Arc::ptr_eq(
            &first.sound.as_ref().unwrap().pcm,
            &second.sound.as_ref().unwrap().pcm
        ));
        assert!(prepare(&sounds(false), Some(&second), 2).sound.is_none());
    }

    #[test]
    fn stopping_never_waits_for_a_read_that_does_not_return() {
        let (load, entered, answer) = barrier();
        let worker = source(load);
        entered.recv().unwrap();
        // The read is still stalled; dropping the worker returns at once.
        drop(worker);
        drop(answer);
    }

    #[test]
    fn a_ring_with_no_sound_worker_says_why_and_stays_quiet() {
        let mut alarm = Alarm {
            unavailable: Some("The alarm sound could not be prepared: no threads".into()),
            quiet: true,
            ..Alarm::default()
        };
        alarm.ring();
        assert!(!alarm.is_ringing());
        assert!(alarm.played.is_empty());
        assert!(alarm.take_complaint().unwrap().contains("no threads"));
    }

    #[test]
    fn themed_countdowns_keep_their_channels_rate_duration_and_seed() {
        use seeddesk_ui::appearance::{
            self,
            theme::{Published, ThemeName},
            Snapshot,
        };
        let _restore = AppearanceGuard::adopt(Snapshot::default());
        for name in ["original", "paper", "sci-fi", "conversation-pit"] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = ThemeName::new(name).unwrap();
            snapshot.theme = Some(std::sync::Arc::new(Published::of(&snapshot.preferences)));
            appearance::adopt(snapshot);
            let rendered = super::render_chime(42).unwrap();
            let stream = super::stream_for(&rendered);
            assert_eq!(stream.rate, rendered.rate);
            assert_eq!(stream.frame_bytes(), usize::from(rendered.channels) * 2);
            assert_eq!(rendered, super::render_chime(42).unwrap());
            assert!(
                rendered.samples.len() / usize::from(rendered.channels)
                    <= rendered.rate as usize * 3
            );
            if name == "original" {
                assert_eq!(rendered.channels, 1);
                assert_eq!(chime(), super::original_chime());
            } else {
                assert_eq!(rendered.channels, 2);
                assert_ne!(rendered, super::render_chime(43).unwrap());
            }
        }
    }

    fn samples() -> Vec<i16> {
        chime()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect()
    }

    #[test]
    fn an_off_event_sound_preference_silences_the_countdown() {
        let guard = AppearanceGuard::adopt(sounds(false));
        assert!(chime().is_empty());
        drop(guard);
        let _default = AppearanceGuard::adopt(seeddesk_ui::appearance::Snapshot::default());
        assert_eq!(chime(), super::original_chime());
    }

    #[test]
    fn one_round_is_as_long_as_it_says_it_is() {
        let bytes = chime();
        assert_eq!(bytes.len() % 2, 0, "whole samples only");
        let seconds = (bytes.len() / 2) as f64 / f64::from(RATE);
        assert!(
            (seconds - ROUND_SECONDS).abs() < 0.01,
            "{seconds} seconds is not the round this app states"
        );
    }

    #[test]
    fn the_alarm_is_audible_with_plenty_of_headroom() {
        let samples = samples();
        let loudest = samples.iter().map(|value| value.unsigned_abs()).max();
        let loudest = f64::from(loudest.expect("samples")) / f64::from(i16::MAX);
        assert!(
            (loudest - PEAK).abs() < 0.01,
            "the loudest sample is {loudest} of what one can hold"
        );
        assert!(
            samples.iter().all(|value| *value != i16::MIN),
            "nothing is pinned against the bottom of a sample"
        );
    }

    #[test]
    fn every_note_begins_from_silence_and_dies_away_to_it() {
        for note in super::NOTES {
            let mut wave = vec![0.0; RATE as usize * 2];
            super::strike_note(&mut wave, note, 0.0);
            assert_eq!(wave[0], 0.0, "a note that begins mid-wave clicks");
            assert!(
                wave[..RATE as usize / 500]
                    .iter()
                    .all(|value| value.abs() < 0.01),
                "the first two milliseconds should ease in gently"
            );
            let end = (super::NOTE_SECONDS * f64::from(RATE)).round() as usize;
            assert!(
                wave[end - RATE as usize / 50..end]
                    .iter()
                    .all(|value| value.abs() < 0.001),
                "the tail should fade before the note stops"
            );
            assert!(wave[end..].iter().all(|value| *value == 0.0));
        }
    }

    #[test]
    fn each_round_has_an_audible_phrase_and_a_quiet_pause() {
        let samples = samples();
        assert!(samples[..RATE as usize]
            .iter()
            .any(|value| value.unsigned_abs() > i16::MAX as u16 / 4));
        let pause = &samples[samples.len() - RATE as usize / 2..];
        assert!(pause.iter().all(|value| *value == 0));
    }

    #[test]
    fn the_same_alarm_is_made_every_time() {
        assert_eq!(chime(), chime());
        assert_eq!(
            chime(),
            super::original_chime(),
            "Original preserves its old chime"
        );
    }

    #[test]
    fn the_chime_is_the_shape_its_stream_says_it_is() {
        assert_eq!(STREAM.rate, RATE);
        assert_eq!(STREAM.frame_bytes(), 2, "one sixteen-bit sample a frame");
        assert_eq!(chime().len() % STREAM.frame_bytes(), 0);
    }

    #[test]
    fn a_session_with_no_sound_server_is_told_so_in_words() {
        for kind in [ErrorKind::NotFound, ErrorKind::ConnectionRefused] {
            assert_eq!(
                complaint(&Error::from(kind)),
                "This session has nothing to play sounds with, so the countdown finished quietly."
            );
        }
        let refused = complaint(&Error::new(ErrorKind::PermissionDenied, "refused"));
        assert!(
            refused.starts_with("The countdown could not be sounded"),
            "{refused}"
        );
    }

    #[test]
    fn a_silent_ring_is_ringing_until_it_is_silenced() {
        let mut alarm = Alarm::new();
        alarm.ring_silently();
        assert!(alarm.is_ringing());
        assert!(alarm.keep_ringing(), "and starts no sound of its own");
        alarm.silence();
        assert!(!alarm.is_ringing());
        assert!(!alarm.keep_ringing());
    }

    #[test]
    fn an_alarm_nobody_has_rung_is_making_no_noise_and_asking_for_nothing() {
        let mut alarm = Alarm::new();
        assert!(!alarm.is_ringing());
        assert!(!alarm.keep_ringing());
        assert!(alarm.take_complaint().is_none());
        alarm.silence();
        assert!(!alarm.is_ringing());
    }

    #[test]
    fn sample_backed_countdown_prepares_verified_wav_and_silences_corrupt_audio() {
        use super::prepare;
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, sounds::Sound, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{Accent, Snapshot};
        use std::sync::Arc;

        let home = std::env::temp_dir().join(format!(
            "seeddesk-stopwatch-wav-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let samples: Vec<i16> = (0..4_800)
            .map(|i| {
                (((i as f64 / 48_000.0) * 880.0 * std::f64::consts::TAU).sin() * 18_000.0) as i16
            })
            .collect();
        let data_bytes = (samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&96_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let sha = bundle_assets::sha256_hex(&wav);
        let bundle_root = repository::bundle_dir(&home, "demo", "alarm", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        // Start with a corrupt WAV on disk before the cache has seen this SHA
        // so N4 retry recovery is tested under the exact same signature.
        seeddesk_atomic_file::write(bundle_root.join("assets/alarm.wav"), b"bad").unwrap();

        let reference = repository::reference("demo", "alarm").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "Alarm".into();
        theme.sounds.countdown = Sound::Sample {
            asset: "alarm".into(),
            gain: 0.3,
            variation: None,
            stereo: false,
        };
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "alarm".into(),
                kind: BundleAssetKind::Audio,
                path: "assets/alarm.wav".into(),
                sha256: sha,
                max_bytes: wav.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });

        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        let mut next = (*previous_available).clone();
        next.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme.clone()),
        });
        repository::adopt_available(Arc::new(next));
        repository::adopt_bundle_home(Some(home.clone()));

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));

        // Initial corrupt WAV fails cleanly to silence (sound == None), and N4
        // ensures the failure is NOT permanently cached across retries.
        let broken = prepare(&snap, None, 100);
        assert!(broken.sound.is_none());

        // Writing the valid WAV under the same signature recovers on retry.
        seeddesk_atomic_file::write(bundle_root.join("assets/alarm.wav"), &wav).unwrap();
        let policy = prepare(&snap, Some(&broken), 150);
        let prepared = policy
            .sound
            .as_ref()
            .expect("failed sample load retries and prepares verified sample WAV");
        assert_eq!(prepared.rate, 48_000);
        assert_eq!(prepared.channels, 1);
        assert!(prepared.pcm.iter().any(|&b| b != 0));

        // Mismatched SHA-256 falls back cleanly to silence (sound == None).
        let mut bad_theme = theme;
        bad_theme.bundle.as_mut().unwrap().assets[0].sha256 = "0".repeat(64);
        let mut bad_avail = (*previous_available).clone();
        bad_avail.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(bad_theme.clone()),
        });
        repository::adopt_available(Arc::new(bad_avail));
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: bad_theme,
        }));
        let mismatched = prepare(&snap, Some(&policy), 300);
        assert!(mismatched.sound.is_none());

        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}
