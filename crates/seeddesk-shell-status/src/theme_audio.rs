//! Synthesizes theme bed, keystroke sounds (key kind only, never characters) and a theme world
//! module's voices on one lazily spawned worker that closes its stream and sleeps when idle.
//! Disabling the bed cuts off immediately; locking, blanking, or other_playback fades out before
//! closing the stream. World-module voices stop at once whenever they may no longer sound.

use std::ops::Add;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub use seeddesk_ui::appearance::theme::sounds::BedTarget as Target;
#[cfg(not(test))]
use seeddesk_ui::appearance::theme::sounds::SampleBank;
use seeddesk_ui::appearance::theme::{
    sounds::{
        theme_sample_fingerprint, Ambient, Keystroke, Sound, SynthVoice, ThemeSampleFingerprint,
        ThemeStream,
    },
    Theme,
};

/// Keystrokes waiting for the worker; more than a burst this size between two
/// of its turns is dropped rather than played late.
const MAX_PENDING_KEYSTROKES: usize = 8;

/// World-module voices waiting for the worker; a burst beyond this between
/// two of its turns is dropped rather than played late.
pub const MAX_QUEUED_SYNTH_VOICES: usize = 64;

#[derive(Clone, Debug)]
pub struct Wanted {
    pub theme: Arc<Theme>,
    /// Background sounds is on (and Event sounds is).
    pub bed: bool,
    /// Typing sounds is on (and Event sounds is).
    pub typing: bool,
    /// Locked, asleep, or the screen blank or off.
    pub paused: bool,
}

/// Compares theme name and bundle specs alongside sounds so two themes (or
/// an updated bundle) with identical sounds JSON but different audio sample
/// SHA-256s are never treated as equal.
fn same_theme(one: &Arc<Theme>, other: &Arc<Theme>) -> bool {
    Arc::ptr_eq(one, other)
        || (one.name == other.name && one.sounds == other.sounds && one.bundle == other.bundle)
}

impl PartialEq for Wanted {
    fn eq(&self, other: &Self) -> bool {
        same_theme(&self.theme, &other.theme)
            && self.bed == other.bed
            && self.typing == other.typing
            && self.paused == other.paused
    }
}

#[derive(Default)]
struct Control {
    wanted: Option<Wanted>,
    other_playback: bool,
    keystrokes: Vec<Keystroke>,
    #[cfg(not(test))]
    samples: Arc<SampleBank>,
    samples_generation: u64,
    samples_fingerprint: Option<ThemeSampleFingerprint>,
    /// Event sounds is on for the theme's world-module voices.
    synth_allowed: bool,
    synth_voices: Vec<SynthVoice>,
    /// Advances whenever voices already sounding must stop at once.
    synth_epoch: u64,
}

/// Whether world-module voices may sound, and for which theme.
type SynthState = (bool, Option<Arc<Theme>>);

impl Control {
    /// Decides whether the off-thread `SampleBank` must be reloaded for the
    /// current `wanted` state (comparing resolved audio asset SHA-256s and
    /// commit/source rather than `sounds` JSON alone so WAV-only updates
    /// reload cleanly). Returns `Some((theme, generation))` when a new load
    /// must start, or `None` when the current bank is up to date or unneeded.
    fn sync_samples(&mut self, home: Option<&Path>) -> Option<(Arc<Theme>, u64)> {
        let next_fingerprint = self.wanted.as_ref().and_then(|wanted| {
            ((wanted.bed || wanted.typing) && wanted.theme.sounds.has_sample_assets())
                .then(|| theme_sample_fingerprint(&wanted.theme, home))
        });
        match next_fingerprint {
            Some(fingerprint) => {
                if self.samples_fingerprint.as_ref() == Some(&fingerprint) {
                    return None;
                }
                self.samples_generation = self.samples_generation.wrapping_add(1);
                #[cfg(not(test))]
                {
                    self.samples = Arc::default();
                }
                self.samples_fingerprint = Some(fingerprint);
                let theme = Arc::clone(&self.wanted.as_ref()?.theme);
                Some((theme, self.samples_generation))
            }
            None => {
                let clear = self.samples_fingerprint.is_some();
                #[cfg(not(test))]
                let clear = clear || !self.samples.is_empty();
                if clear {
                    self.samples_generation = self.samples_generation.wrapping_add(1);
                    #[cfg(not(test))]
                    {
                        self.samples = Arc::default();
                    }
                    self.samples_fingerprint = None;
                }
                None
            }
        }
    }
    /// The bed the person wants to hear, if the theme has one.
    fn bed(&self) -> Option<&Ambient> {
        self.wanted
            .as_ref()
            .filter(|wanted| wanted.bed)
            .and_then(|wanted| wanted.theme.sounds.ambient.as_deref())
    }

    /// Full while the person wants the bed and nothing stands in its way;
    /// nothing otherwise. A bed switched off, or a theme without one, is cut
    /// off rather than faded.
    fn target(&self) -> Target {
        let Some(wanted) = &self.wanted else {
            return Target {
                level: 0.0,
                immediate: true,
            };
        };
        let has_bed = self.bed().is_some();
        Target {
            level: if has_bed && !wanted.paused && !self.other_playback {
                1.0
            } else {
                0.0
            },
            immediate: !has_bed,
        }
    }

    /// What `key` sounds like now; nothing while typing is to be quiet.
    fn keystroke_sound(&self, key: Keystroke) -> Option<&Sound> {
        let wanted = self.wanted.as_ref()?;
        let sound = wanted.theme.sounds.typing.as_ref()?.get(key);
        (wanted.typing && !wanted.paused && !sound.is_silent()).then_some(sound)
    }

    fn accepts_keystroke(&self, key: Keystroke) -> bool {
        self.keystroke_sound(key).is_some() && self.keystrokes.len() < MAX_PENDING_KEYSTROKES
    }

    /// World-module voices may sound: Event sounds is on for them, the
    /// screen is in use, and no other playback holds the speakers.
    fn synth_audible(&self) -> bool {
        self.synth_allowed
            && !self.other_playback
            && self.wanted.as_ref().is_some_and(|wanted| !wanted.paused)
    }

    fn synth_state(&self) -> SynthState {
        (
            self.synth_audible(),
            self.wanted.as_ref().map(|wanted| Arc::clone(&wanted.theme)),
        )
    }

    /// Stops every voice queued or sounding once voices may no longer sound
    /// or another theme took over. None sounds while they may not.
    fn settle_synth(&mut self, before: SynthState) {
        let (audible, theme) = before;
        let theme_stayed = match (&theme, &self.wanted) {
            (Some(theme), Some(wanted)) => same_theme(theme, &wanted.theme),
            (None, None) => true,
            _ => false,
        };
        if audible && (!self.synth_audible() || !theme_stayed) {
            self.clear_synth();
        }
    }

    fn clear_synth(&mut self) {
        self.synth_voices.clear();
        self.synth_epoch = self.synth_epoch.wrapping_add(1);
    }

    /// Queues the voices that fit while voices may sound; how many did.
    fn queue_synth(&mut self, voices: &[SynthVoice]) -> usize {
        if !self.synth_audible() {
            return 0;
        }
        let room = MAX_QUEUED_SYNTH_VOICES.saturating_sub(self.synth_voices.len());
        let before = self.synth_voices.len();
        self.synth_voices.extend(
            voices
                .iter()
                .filter_map(|voice| voice.bounded())
                .filter(|voice| voice.gain > 0.0)
                .take(room),
        );
        self.synth_voices.len() - before
    }
}

/// How long the stream stays open after world-module voices end. The
/// stream is written about 60 ms ahead of the speakers and closing it drops
/// whatever the server has not yet played, which would cut a voice's tail,
/// or a short voice whole.
const SYNTH_DRAIN: Duration = Duration::from_millis(250);

/// The worker's side of world-module voices: which silencing it last
/// heard, and until when the stream must stay open for voices it wrote.
struct SynthDrain<T> {
    heard_epoch: u64,
    until: Option<T>,
}

impl<T> Default for SynthDrain<T> {
    fn default() -> Self {
        Self {
            heard_epoch: 0,
            until: None,
        }
    }
}

impl<T: Copy + PartialOrd + Add<Duration, Output = T>> SynthDrain<T> {
    /// One worker turn: a silencing first, at once and without draining
    /// (voices queued after it were taken under the new wishes), then the
    /// new voices. `voices` is left empty, keeping its storage.
    fn turn(
        &mut self,
        sounding: &mut ThemeStream,
        epoch: u64,
        voices: &mut Vec<SynthVoice>,
        now: T,
    ) {
        if epoch != self.heard_epoch {
            self.heard_epoch = epoch;
            sounding.clear_synth();
            self.until = None;
        }
        for voice in voices.drain(..) {
            sounding.play_synth(voice);
        }
        if sounding.synth_sounding() {
            self.until = Some(now + SYNTH_DRAIN);
        }
    }

    fn holds(&self, now: T) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}

/// The worker closes its stream once nothing sounds — no bed, keystroke or
/// world-module voice — typing's linger has passed, and the server has
/// played the last voice it was given.
fn may_close<T: Copy + PartialOrd + Add<Duration, Output = T>>(
    sounding: &ThemeStream,
    typing: bool,
    now: T,
    linger_until: T,
    drain: &SynthDrain<T>,
) -> bool {
    sounding.idle() && (!typing || now >= linger_until) && !drain.holds(now)
}

#[cfg(any(test, feature = "test-support"))]
pub use fixture::{Recorded, RecordedSynth};

/// Everything the stream decided on this thread, oldest first.
#[cfg(any(test, feature = "test-support"))]
pub fn recorded() -> Vec<Recorded> {
    fixture::RECORDED.with(|recorded| recorded.borrow().clone())
}

/// The world-module voices the stream sounded on this thread, and how often
/// it silenced them.
#[cfg(any(test, feature = "test-support"))]
pub fn recorded_synth() -> RecordedSynth {
    fixture::SYNTH.with(|recorded| recorded.borrow().clone())
}

/// Forgets this thread's wishes and recordings. The harness may run tests
/// one after another on the same thread, which would otherwise hand a test
/// the stream an earlier one left behind.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_for_test() {
    #[cfg(feature = "test-support")]
    record_for_test();
    fixture::reset();
}

pub fn want(wanted: Wanted) {
    update(true, |control| {
        if control.wanted.as_ref() != Some(&wanted) {
            control.wanted = Some(wanted);
            #[cfg(all(not(test), feature = "fault-injection"))]
            crate::sound::note_bed(control.bed(), control.target());
        }
    });
}

pub fn other_playback(playing: bool) {
    // Called from the sound-server thread, where thread-local `available()` is
    // not adopted: never re-fingerprint or drop the desktop thread's SampleBank.
    update(false, |control| {
        if control.other_playback != playing {
            control.other_playback = playing;
            #[cfg(all(not(test), feature = "fault-injection"))]
            crate::sound::note_bed(control.bed(), control.target());
        }
    });
}

/// Whether Event sounds is on for the current theme's world-module voices.
/// Nothing is played until the desktop says so; switching it off silences
/// every voice at once.
pub fn allow_synth_voices(allowed: bool) {
    update(false, |control| control.synth_allowed = allowed);
}

/// Sounds the voices a theme's world module started, each number brought
/// into its range; how many were taken. None is taken while locked, asleep,
/// with the screen blank or off, while another application plays, or while
/// Event sounds is off; beyond [`MAX_QUEUED_SYNTH_VOICES`] waiting, the rest
/// of a burst is dropped.
pub fn play_synth_voices(voices: &[SynthVoice]) -> usize {
    let mut taken = 0;
    update(false, |control| taken = control.queue_synth(voices));
    taken
}

/// Silences every world-module voice at once, queued or sounding.
pub fn clear_synth_voices() {
    update(false, Control::clear_synth);
}

/// One key went down that the shell judged typing into a window.
pub fn keystroke(key: Keystroke) {
    update(false, |control| {
        #[cfg(all(not(test), feature = "fault-injection"))]
        if let Some(sound) = control.keystroke_sound(key) {
            crate::sound::note_keystroke(key.name(), sound);
        }
        if control.accepts_keystroke(key) {
            control.keystrokes.push(key);
        }
    });
}

#[cfg(not(test))]
mod held {
    use super::Control;
    use crate::sound::Continuous;
    use seeddesk_core::clock;
    use seeddesk_ui::appearance::theme::{
        repository,
        sounds::{SampleBank, ThemeStream, STREAM_RATE},
        Theme,
    };
    use seeddesk_wait::{Interest, Once, Wake};
    use std::{
        os::fd::AsFd,
        path::PathBuf,
        sync::{Arc, Mutex, OnceLock},
        time::Duration,
    };

    static CONTROL: Mutex<Option<Control>> = Mutex::new(None);
    /// The worker's wakeup handle, once it exists; `None` if it could not start.
    static WORKER: OnceLock<Option<Arc<Wake>>> = OnceLock::new();
    /// How long the stream stays open after the last keystroke, so the next
    /// one is not delayed by opening it again.
    const LINGER: Duration = Duration::from_secs(3);
    /// The most PCM made in one turn: 20 ms.
    const MAX_FRAMES: usize = STREAM_RATE as usize / 50;

    fn spawn_sample_loader(
        theme: Arc<Theme>,
        available: Arc<repository::AvailableThemes>,
        home: Option<PathBuf>,
        generation: u64,
    ) {
        let _ = std::thread::Builder::new()
            .name("seeddesk-theme-samples".to_owned())
            .spawn(move || {
                repository::adopt_available(available);
                let bank = Arc::new(SampleBank::load_for_theme(&theme, home.as_deref()));
                let mut wake_worker = false;
                {
                    let mut control = CONTROL.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(control) = control.as_mut() {
                        if control.samples_generation == generation {
                            control.samples = bank;
                            wake_worker = true;
                        }
                    }
                }
                if wake_worker {
                    if let Some(Some(wake)) = WORKER.get() {
                        let _ = wake.wake();
                    }
                }
            });
    }

    pub(super) fn update(refresh_samples: bool, change: impl FnOnce(&mut Control)) {
        let home = refresh_samples.then(repository::bundle_home).flatten();
        let (changed, active, load_samples) = {
            let mut control = CONTROL.lock().unwrap_or_else(|p| p.into_inner());
            let control = control.get_or_insert_with(Control::default);
            let before = (
                control.target(),
                control.keystrokes.len(),
                control.wanted.clone(),
                control.samples_fingerprint.clone(),
                control.synth_voices.len(),
                control.synth_epoch,
            );
            change(control);
            let target = control.target();
            let load_samples = if refresh_samples {
                control.sync_samples(home.as_deref())
            } else {
                None
            };
            (
                (
                    target,
                    control.keystrokes.len(),
                    control.wanted.clone(),
                    control.samples_fingerprint.clone(),
                    control.synth_voices.len(),
                    control.synth_epoch,
                ) != before,
                target.level > 0.0
                    || !control.keystrokes.is_empty()
                    || !control.synth_voices.is_empty(),
                load_samples,
            )
        };
        // Prepare bundle WAV samples off both the desktop main thread and the
        // audio render thread; stale completions are discarded by generation.
        if let Some((theme, generation)) = load_samples {
            let available = repository::available();
            spawn_sample_loader(theme, available, home, generation);
        }
        // No thread is started for a desktop whose person never turns the
        // sounds on.
        if !changed || !active && WORKER.get().is_none() {
            return;
        }
        let worker = WORKER.get_or_init(|| {
            let wake = Arc::new(Wake::new().ok()?);
            let worker_wake = Arc::clone(&wake);
            std::thread::Builder::new()
                .name("seeddesk-theme-audio".to_owned())
                .spawn(move || run(worker_wake))
                .ok()?;
            Some(wake)
        });
        if let Some(wake) = worker {
            let _ = wake.wake();
        }
    }

    /// A different bed each session; nothing depends on which.
    fn seed() -> u64 {
        clock::wall_since_epoch().as_nanos() as u64
    }

    fn run(wake: Arc<Wake>) {
        let mut sounding = ThemeStream::new(seed());
        let mut stream: Option<Continuous> = None;
        let mut linger_until = clock::behaviour();
        let mut announced = false;
        let mut synth_drain = super::SynthDrain::default();
        // Swapped with the queue each turn, so neither side allocates anew.
        let mut synth_voices = Vec::with_capacity(super::MAX_QUEUED_SYNTH_VOICES);
        let mut block = vec![0_i16; MAX_FRAMES * 2];
        loop {
            let (wanted, ambient, samples, target, keystrokes, synth_epoch) = {
                let mut control = CONTROL.lock().unwrap_or_else(|p| p.into_inner());
                let control = control.get_or_insert_with(Control::default);
                (
                    control.wanted.clone(),
                    control.bed().cloned(),
                    Arc::clone(&control.samples),
                    control.target(),
                    std::mem::take(&mut control.keystrokes),
                    {
                        std::mem::swap(&mut control.synth_voices, &mut synth_voices);
                        control.synth_epoch
                    },
                )
            };
            synth_drain.turn(
                &mut sounding,
                synth_epoch,
                &mut synth_voices,
                clock::behaviour(),
            );
            if let Err(reason) = sounding.settle_with_samples(ambient.as_ref(), samples, target) {
                eprintln!("theme_audio_invalid reason={reason}");
            }
            if let Some(typing) = wanted
                .as_ref()
                .and_then(|w| w.theme.sounds.typing.as_deref())
            {
                for key in keystrokes {
                    if sounding.strike(typing.get(key)) {
                        linger_until = clock::behaviour() + LINGER;
                    }
                }
            }
            let typing = wanted.as_ref().is_some_and(|wanted| wanted.typing);
            if super::may_close(
                &sounding,
                typing,
                clock::behaviour(),
                linger_until,
                &synth_drain,
            ) {
                // Closing the connection ends the stream and anything it held.
                stream = None;
                let _ = seeddesk_wait::ready(
                    &*wake,
                    Interest::Readable,
                    &Once::after(Duration::from_secs(3_600)),
                );
                let _ = wake.clear();
                continue;
            }
            if stream.is_none() {
                match Continuous::open("theme-ambient") {
                    Ok(opened) => {
                        announced = false;
                        stream = Some(opened);
                    }
                    Err(error) => {
                        if !announced {
                            announced = true;
                            eprintln!("theme_audio_unplayable error={error:#}");
                        }
                        // Keystrokes are moments; none is kept for later, and
                        // the bed is asked for afresh once a server answers.
                        sounding.silence();
                        let _ = seeddesk_wait::ready(
                            &*wake,
                            Interest::Readable,
                            &Once::after(Duration::from_secs(5)),
                        );
                        let _ = wake.clear();
                        continue;
                    }
                }
            }
            let open = stream.as_mut().expect("the stream was just opened");
            match open.wanted() {
                Ok(bytes) if bytes >= 4 => {
                    let frames = (bytes / 4).min(MAX_FRAMES);
                    sounding.fill(&mut block[..frames * 2]);
                    if open.write(&block[..frames * 2]).is_err() {
                        stream = None;
                    }
                    continue;
                }
                Ok(_) => {}
                Err(_) => {
                    stream = None;
                    continue;
                }
            }
            let _ = open.wait_ready_or(wake.as_fd(), Duration::from_millis(250));
            let _ = wake.clear();
        }
    }
}

/// Records what changed, so tests read the stream's decisions without a
/// sound device. Production starts or wakes the worker instead.
#[cfg(any(test, feature = "test-support"))]
mod fixture {
    use super::{Control, SynthVoice, Target};
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Recorded {
        Bed(Target),
        Keystroke(&'static str),
    }

    /// World-module voices the stream sounded, oldest first, and how often
    /// it silenced those still sounding.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct RecordedSynth {
        pub played: Vec<SynthVoice>,
        pub silenced: u64,
    }

    thread_local! {
        pub(super) static CONTROL: RefCell<Control> = RefCell::new(Control::default());
        pub static RECORDED: RefCell<Vec<Recorded>> = const { RefCell::new(Vec::new()) };
        pub static SYNTH: RefCell<RecordedSynth> = RefCell::default();
    }

    pub(super) fn reset() {
        CONTROL.with(|control| *control.borrow_mut() = Control::default());
        RECORDED.with(|recorded| recorded.borrow_mut().clear());
        SYNTH.with(|recorded| *recorded.borrow_mut() = RecordedSynth::default());
    }

    pub(super) fn update(refresh_samples: bool, change: impl FnOnce(&mut Control)) {
        let home = refresh_samples
            .then(seeddesk_ui::appearance::theme::repository::bundle_home)
            .flatten();
        CONTROL.with(|control| {
            let mut control = control.borrow_mut();
            let before = control.target();
            let synth_epoch = control.synth_epoch;
            change(&mut control);
            SYNTH.with(|recorded| {
                let mut recorded = recorded.borrow_mut();
                recorded.silenced += control.synth_epoch.wrapping_sub(synth_epoch);
                recorded.played.append(&mut control.synth_voices);
            });
            if refresh_samples {
                let _ = control.sync_samples(home.as_deref());
            }
            let after = control.target();
            RECORDED.with(|recorded| {
                let mut recorded = recorded.borrow_mut();
                if before != after {
                    recorded.push(Recorded::Bed(after));
                }
                for key in control.keystrokes.drain(..) {
                    recorded.push(Recorded::Keystroke(key.name()));
                }
            });
        });
    }
}

#[cfg(feature = "test-support")]
thread_local! {
    static TEST_RECORDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Select the theme-audio recorder on this test thread only.
#[cfg(feature = "test-support")]
pub fn record_for_test() {
    TEST_RECORDING.with(|recording| recording.set(true));
}

fn update(refresh_samples: bool, change: impl FnOnce(&mut Control)) {
    // Whatever changed, voices stop at once when they may no longer sound.
    let change = |control: &mut Control| {
        let before = control.synth_state();
        change(control);
        control.settle_synth(before);
    };
    #[cfg(test)]
    fixture::update(refresh_samples, change);
    #[cfg(not(test))]
    {
        #[cfg(feature = "test-support")]
        if TEST_RECORDING.with(std::cell::Cell::get) {
            fixture::update(refresh_samples, change);
            return;
        }
        held::update(refresh_samples, change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_ui::appearance::theme::bundle::{
        BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
    };
    use seeddesk_ui::appearance::theme::repository;
    use seeddesk_ui::appearance::theme::sounds::{SynthWaveform, Typing};

    fn voice() -> SynthVoice {
        SynthVoice {
            waveform: SynthWaveform::DampedHarmonic,
            frequency_hz: 330.0,
            duration_ms: 120.0,
            gain: 0.3,
            attack_ms: 2.0,
            decay_ms: 40.0,
            brightness: 0.6,
            pan: 0.25,
        }
    }

    fn themed(name: &str) -> Arc<Theme> {
        let mut theme = Theme::original();
        theme.name = name.to_owned();
        Arc::new(theme)
    }

    fn wanted(theme: &Arc<Theme>, paused: bool) -> Wanted {
        Wanted {
            theme: Arc::clone(theme),
            bed: false,
            typing: false,
            paused,
        }
    }

    /// A theme in use, its voices allowed, on a fresh stream.
    fn audible(theme: &Arc<Theme>) {
        reset_for_test();
        want(wanted(theme, false));
        allow_synth_voices(true);
    }

    #[test]
    fn synth_voices_wait_until_allowed_and_a_burst_stops_at_the_queue_cap() {
        let theme = themed("synth-cap");
        reset_for_test();
        want(wanted(&theme, false));
        assert_eq!(
            play_synth_voices(&[voice()]),
            0,
            "Event sounds is not on yet"
        );
        allow_synth_voices(true);
        assert_eq!(play_synth_voices(&[voice(); 100]), MAX_QUEUED_SYNTH_VOICES);
        assert_eq!(recorded_synth().played.len(), MAX_QUEUED_SYNTH_VOICES);

        // Between two of the worker's turns, the queue holds at most the cap.
        let mut control = Control {
            wanted: Some(wanted(&theme, false)),
            synth_allowed: true,
            ..Control::default()
        };
        assert_eq!(control.queue_synth(&[voice(); 40]), 40);
        assert_eq!(control.queue_synth(&[voice(); 40]), 24);
        assert_eq!(control.queue_synth(&[voice()]), 0);
        assert_eq!(control.synth_voices.len(), MAX_QUEUED_SYNTH_VOICES);

        // Voices are brought into range; unfinite or silent ones are not taken.
        control.synth_voices.clear();
        let wild = SynthVoice {
            gain: 9.0,
            pan: 4.0,
            ..voice()
        };
        let broken = SynthVoice {
            frequency_hz: f32::NAN,
            ..voice()
        };
        let silent = SynthVoice {
            gain: 0.0,
            ..voice()
        };
        assert_eq!(control.queue_synth(&[wild, broken, silent]), 1);
        assert_eq!(control.synth_voices, vec![wild.bounded().unwrap()]);
        reset_for_test();
    }

    #[test]
    fn switching_synth_voices_off_silences_them_at_once() {
        let theme = themed("synth-off");
        audible(&theme);
        assert_eq!(play_synth_voices(&[voice(); 3]), 3);
        assert_eq!(recorded_synth().silenced, 0);
        allow_synth_voices(false);
        assert_eq!(recorded_synth().silenced, 1);
        assert_eq!(play_synth_voices(&[voice()]), 0);

        allow_synth_voices(true);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        clear_synth_voices();
        assert_eq!(recorded_synth().silenced, 2);

        // Queued voices go too, not only those already sounding.
        let mut control = Control {
            wanted: Some(wanted(&theme, false)),
            synth_allowed: true,
            ..Control::default()
        };
        control.queue_synth(&[voice(); 5]);
        let before = control.synth_state();
        control.synth_allowed = false;
        control.settle_synth(before);
        assert!(control.synth_voices.is_empty());
        assert_eq!(control.synth_epoch, 1);
        reset_for_test();
    }

    #[test]
    fn a_theme_switch_silences_synth_voices_but_another_wish_does_not() {
        let theme = themed("synth-first");
        audible(&theme);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        want(Wanted {
            typing: true,
            ..wanted(&theme, false)
        });
        assert_eq!(recorded_synth().silenced, 0);
        want(wanted(&themed("synth-second"), false));
        assert_eq!(recorded_synth().silenced, 1);
        assert_eq!(play_synth_voices(&[voice()]), 1, "the new theme may sound");
        reset_for_test();
    }

    #[test]
    fn pausing_silences_synth_voices_and_refuses_new_ones_until_resumed() {
        let theme = themed("synth-pause");
        audible(&theme);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        want(wanted(&theme, true));
        assert_eq!(recorded_synth().silenced, 1);
        assert_eq!(play_synth_voices(&[voice(); 4]), 0);
        want(wanted(&theme, false));
        assert_eq!(recorded_synth().silenced, 1);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        assert_eq!(recorded_synth().played.len(), 2);
        reset_for_test();
    }

    #[test]
    fn other_playback_silences_synth_voices_while_it_lasts() {
        let theme = themed("synth-other");
        audible(&theme);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        other_playback(true);
        assert_eq!(recorded_synth().silenced, 1);
        assert_eq!(play_synth_voices(&[voice()]), 0);
        other_playback(false);
        assert_eq!(play_synth_voices(&[voice()]), 1);
        assert_eq!(recorded_synth().silenced, 1);
        reset_for_test();
    }

    /// Fills the stream for `ms` in the worker's 20 ms blocks.
    fn sound_for(sounding: &mut ThemeStream, ms: u64) {
        let mut block = vec![0_i16; 960 * 2];
        for _ in 0..ms / 20 {
            sounding.fill(&mut block);
        }
    }

    #[test]
    fn the_stream_stays_open_until_the_server_has_played_the_last_voice() {
        let ms = Duration::from_millis;
        let mut sounding = ThemeStream::new(5);
        let mut drain = SynthDrain::default();
        let closes = |sounding: &ThemeStream, drain: &SynthDrain<Duration>, now| {
            may_close(sounding, false, now, Duration::ZERO, drain)
        };
        assert!(closes(&sounding, &drain, ms(0)));
        // A voice shorter than what the stream is written ahead.
        let mut voices = vec![SynthVoice {
            duration_ms: 40.0,
            ..voice()
        }];
        drain.turn(&mut sounding, 0, &mut voices, ms(0));
        assert!(voices.is_empty() && voices.capacity() > 0);
        assert!(!closes(&sounding, &drain, ms(0)));
        sound_for(&mut sounding, 40);
        drain.turn(&mut sounding, 0, &mut voices, ms(1));
        assert!(sounding.idle(), "everything is written");
        assert!(!closes(&sounding, &drain, ms(1)), "but not yet heard");
        assert!(!closes(&sounding, &drain, ms(200)));
        assert!(closes(&sounding, &drain, SYNTH_DRAIN));

        // A longer voice keeps it open while it sounds, then for its tail.
        let mut voices = vec![voice()];
        drain.turn(&mut sounding, 0, &mut voices, ms(1_000));
        for turn in 1..6 {
            sound_for(&mut sounding, 20);
            let now = ms(1_000 + turn * 20);
            drain.turn(&mut sounding, 0, &mut voices, now);
            assert!(!closes(&sounding, &drain, now));
        }
        sound_for(&mut sounding, 20);
        drain.turn(&mut sounding, 0, &mut voices, ms(1_120));
        assert!(sounding.idle());
        assert!(!closes(&sounding, &drain, ms(1_300)));
        assert!(closes(&sounding, &drain, ms(1_120) + SYNTH_DRAIN));

        // Typing's linger still holds an idle stream open until it passes.
        assert!(!may_close(&sounding, true, ms(5_000), ms(5_001), &drain));
        assert!(may_close(&sounding, true, ms(5_001), ms(5_001), &drain));
    }

    #[test]
    fn a_silencing_closes_the_stream_at_once_without_draining() {
        let ms = Duration::from_millis;
        let theme = themed("synth-close");
        // Each way voices are silenced advances the epoch the worker reads.
        let silencings: [fn(); 4] = [
            || allow_synth_voices(false),
            || want(wanted(&themed("synth-close"), true)),
            || other_playback(true),
            clear_synth_voices,
        ];
        for silence in silencings {
            audible(&theme);
            assert_eq!(play_synth_voices(&[voice()]), 1);
            let mut sounding = ThemeStream::new(9);
            let mut drain = SynthDrain::default();
            let mut voices = recorded_synth().played;
            drain.turn(&mut sounding, 0, &mut voices, ms(0));
            sound_for(&mut sounding, 20);
            assert!(!may_close(&sounding, false, ms(20), ms(0), &drain));

            silence();
            let epoch = recorded_synth().silenced;
            assert_eq!(epoch, 1);
            drain.turn(&mut sounding, epoch, &mut Vec::new(), ms(21));
            assert!(sounding.idle());
            assert!(may_close(&sounding, false, ms(21), ms(0), &drain));
        }
        reset_for_test();
    }

    fn sample_typing_theme(reference: &str, sha: &str) -> Theme {
        let mut theme = Theme::original();
        theme.name = reference.to_owned();
        theme.label = "Typed".into();
        theme.sounds.typing = Some(Box::new(Typing {
            ordinary: Sound::Sample {
                asset: "tap".into(),
                gain: 0.25,
                variation: None,
                stereo: false,
            },
            enter: None,
            backspace: None,
            space: None,
        }));
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "tap".into(),
                kind: BundleAssetKind::Audio,
                path: "assets/tap.wav".into(),
                sha256: sha.to_owned(),
                max_bytes: 1024,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        theme
    }

    #[test]
    fn wav_only_sha_or_commit_update_reloads_sample_bank_even_when_sounds_json_is_unchanged() {
        let reference = repository::reference("demo", "wavreload").unwrap();
        let sha_v1 = "a".repeat(64);
        let sha_v2 = "b".repeat(64);
        let commit_v1 = "0123456789abcdef0123456789abcdef01234567";
        let commit_v2 = "fedcba9876543210fedcba9876543210fedcba98";

        let theme_v1 = sample_typing_theme(&reference, &sha_v1);
        let theme_v2 = sample_typing_theme(&reference, &sha_v2);
        // Identical `sounds` JSON, different WAV SHA-256: Wanted::eq must not match.
        assert_eq!(theme_v1.sounds, theme_v2.sounds);
        let wanted_v1 = Wanted {
            theme: Arc::new(theme_v1.clone()),
            bed: false,
            typing: true,
            paused: false,
        };
        let wanted_v2 = Wanted {
            theme: Arc::new(theme_v2.clone()),
            bed: false,
            typing: true,
            paused: false,
        };
        assert_ne!(wanted_v1, wanted_v2);

        let previous_available = repository::available();
        let mut avail_v1 = (*previous_available).clone();
        avail_v1.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit_v1.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme_v1.clone()),
        });
        repository::adopt_available(Arc::new(avail_v1));

        // Published theme strips `bundle`; Control still fingerprints via catalogue.
        let published_theme = Arc::new(Theme {
            bundle: None,
            ..theme_v1
        });
        let mut control = Control {
            wanted: Some(Wanted {
                theme: Arc::clone(&published_theme),
                bed: false,
                typing: true,
                paused: false,
            }),
            ..Control::default()
        };
        let (_, gen1) = control
            .sync_samples(None)
            .expect("initial load triggers sample worker");
        assert!(
            control.sync_samples(None).is_none(),
            "unchanged WAV SHA-256 does not redundantly reload"
        );

        // Update ONLY the WAV SHA-256 / commit in the repository catalogue
        // while keeping the exact same Arc<Theme> (simulating same-theme WAV update).
        let mut avail_v2 = (*previous_available).clone();
        avail_v2.themes.push(repository::AvailableTheme {
            reference,
            repository: Some("demo".into()),
            commit: Some(commit_v2.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme_v2),
        });
        repository::adopt_available(Arc::new(avail_v2));
        let (_, gen2) = control
            .sync_samples(None)
            .expect("WAV-only SHA/commit update must trigger SampleBank reload");
        assert_ne!(gen1, gen2);

        // F1: Calling `other_playback()` (which runs on the sound-server thread
        // where thread-local `available()` is empty) must NEVER re-fingerprint
        // or clobber the active SampleBank established by `want()`.
        reset_for_test();
        want(Wanted {
            theme: Arc::clone(&published_theme),
            bed: false,
            typing: true,
            paused: false,
        });
        let (fp_before, gen_before) = fixture::CONTROL.with(|c| {
            let c = c.borrow();
            (c.samples_fingerprint.clone(), c.samples_generation)
        });
        assert!(fp_before.is_some());
        // Simulate sound-server thread state where `available()` is empty.
        repository::adopt_available(Arc::new(repository::AvailableThemes::default()));
        other_playback(true);
        other_playback(false);
        let (fp_after, gen_after) = fixture::CONTROL.with(|c| {
            let c = c.borrow();
            (c.samples_fingerprint.clone(), c.samples_generation)
        });
        assert_eq!(fp_after, fp_before);
        assert_eq!(gen_after, gen_before);
        reset_for_test();

        repository::adopt_available(previous_available);
    }
}
