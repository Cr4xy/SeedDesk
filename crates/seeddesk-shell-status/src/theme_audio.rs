//! Synthesizes theme bed and keystroke sounds (key kind only, never characters) on one lazily
//! spawned worker that closes its stream and sleeps when idle. Disabling the bed cuts off
//! immediately; locking, blanking, or other_playback fades out before closing the stream.

use std::sync::Arc;

use seeddesk_ui::appearance::theme::{sounds::Keystroke, Theme};

/// Keystrokes waiting for the worker; more than a burst this size between two
/// of its turns is dropped rather than played late.
const MAX_PENDING_KEYSTROKES: usize = 8;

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

impl PartialEq for Wanted {
    fn eq(&self, other: &Self) -> bool {
        // The theme is compared by identity first: the shell resolves it once
        // per appearance change, so this is a pointer comparison per request.
        (Arc::ptr_eq(&self.theme, &other.theme) || self.theme.sounds == other.theme.sounds)
            && self.bed == other.bed
            && self.typing == other.typing
            && self.paused == other.paused
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub level: f64,
    pub immediate: bool,
}

#[derive(Default)]
struct Control {
    wanted: Option<Wanted>,
    other_playback: bool,
    keystrokes: Vec<Keystroke>,
}

impl Control {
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
        let has_bed = wanted.bed && wanted.theme.sounds.ambient.is_some();
        Target {
            level: if has_bed && !wanted.paused && !self.other_playback {
                1.0
            } else {
                0.0
            },
            immediate: !has_bed,
        }
    }

    fn sounds_keystroke(&self, key: Keystroke) -> bool {
        self.wanted.as_ref().is_some_and(|wanted| {
            wanted.typing
                && !wanted.paused
                && wanted
                    .theme
                    .sounds
                    .typing
                    .as_ref()
                    .is_some_and(|typing| !typing.get(key).is_silent())
        })
    }

    fn accepts_keystroke(&self, key: Keystroke) -> bool {
        self.sounds_keystroke(key) && self.keystrokes.len() < MAX_PENDING_KEYSTROKES
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use fixture::Recorded;

/// Everything the stream decided on this thread, oldest first.
#[cfg(any(test, feature = "test-support"))]
pub fn recorded() -> Vec<Recorded> {
    fixture::RECORDED.with(|recorded| recorded.borrow().clone())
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
    update(|control| {
        if control.wanted.as_ref() != Some(&wanted) {
            control.wanted = Some(wanted);
        }
    });
}

pub fn other_playback(playing: bool) {
    update(|control| control.other_playback = playing);
}

/// One key went down that the shell judged typing into a window.
pub fn keystroke(key: Keystroke) {
    update(|control| {
        #[cfg(all(not(test), feature = "fault-injection"))]
        if control.sounds_keystroke(key) {
            crate::sound::note_sound(key.name());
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
    use seeddesk_ui::appearance::theme::sounds::{Ambient, Generator, STREAM_RATE};
    use seeddesk_wait::{Interest, Once, Wake};
    use std::{
        os::fd::AsFd,
        sync::{Arc, Mutex, OnceLock},
        time::Duration,
    };

    const FADE_IN_SECONDS: f64 = 3.0;
    const FADE_OUT_SECONDS: f64 = 1.5;
    static CONTROL: Mutex<Option<Control>> = Mutex::new(None);
    /// The worker's wakeup handle, once it exists; `None` if it could not start.
    static WORKER: OnceLock<Option<Arc<Wake>>> = OnceLock::new();
    /// How long the stream stays open after the last keystroke, so the next
    /// one is not delayed by opening it again.
    const LINGER: Duration = Duration::from_secs(3);
    /// The most PCM made in one turn: 20 ms.
    const MAX_FRAMES: usize = STREAM_RATE as usize / 50;

    pub(super) fn update(change: impl FnOnce(&mut Control)) {
        let (changed, active) = {
            let mut control = CONTROL.lock().unwrap_or_else(|p| p.into_inner());
            let control = control.get_or_insert_with(Control::default);
            let before = (
                control.target(),
                control.keystrokes.len(),
                control.wanted.clone(),
            );
            change(control);
            let target = control.target();
            (
                (target, control.keystrokes.len(), control.wanted.clone()) != before,
                target.level > 0.0 || !control.keystrokes.is_empty(),
            )
        };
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
        let mut seed = seed();
        let mut playing: Option<(Option<Ambient>, Generator)> = None;
        let mut stream: Option<Continuous> = None;
        let mut last_level = None;
        let mut linger_until = clock::behaviour();
        let mut announced = false;
        let mut block = vec![0_i16; MAX_FRAMES * 2];
        loop {
            let (wanted, target, keystrokes) = {
                let mut control = CONTROL.lock().unwrap_or_else(|p| p.into_inner());
                let control = control.get_or_insert_with(Control::default);
                (
                    control.wanted.clone(),
                    control.target(),
                    std::mem::take(&mut control.keystrokes),
                )
            };
            let ambient = wanted
                .as_ref()
                .filter(|wanted| wanted.bed)
                .and_then(|wanted| wanted.theme.sounds.ambient.as_deref());
            if playing
                .as_ref()
                .is_none_or(|(current, _)| current.as_ref() != ambient)
            {
                seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                match Generator::new(ambient, seed) {
                    Ok(generator) => playing = Some((ambient.cloned(), generator)),
                    Err(reason) => {
                        eprintln!("theme_audio_invalid reason={reason}");
                        playing = Some((
                            ambient.cloned(),
                            Generator::new(None, seed).expect("no bed"),
                        ));
                    }
                }
                last_level = None;
            }
            let (_, generator) = playing.as_mut().expect("a generator was just made");
            if last_level != Some(target.level) || target.immediate && generator.level() > 0.0 {
                let seconds = if target.immediate {
                    0.0
                } else if target.level > generator.level() {
                    FADE_IN_SECONDS
                } else {
                    FADE_OUT_SECONDS
                };
                generator.fade_to(target.level, seconds);
                last_level = Some(target.level);
            }
            if let Some(typing) = wanted
                .as_ref()
                .and_then(|w| w.theme.sounds.typing.as_deref())
            {
                for key in keystrokes {
                    seed = seed.wrapping_add(1);
                    if generator.strike(typing.get(key), seed) {
                        linger_until = clock::behaviour() + LINGER;
                    }
                }
            }
            let typing = wanted.as_ref().is_some_and(|wanted| wanted.typing);
            if generator.idle() && (!typing || clock::behaviour() >= linger_until) {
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
                        generator.silence();
                        last_level = None;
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
                    generator.fill(&mut block[..frames * 2]);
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
    use super::{Control, Target};
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Recorded {
        Bed(Target),
        Keystroke(&'static str),
    }

    thread_local! {
        static CONTROL: RefCell<Control> = RefCell::new(Control::default());
        pub static RECORDED: RefCell<Vec<Recorded>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn reset() {
        CONTROL.with(|control| *control.borrow_mut() = Control::default());
        RECORDED.with(|recorded| recorded.borrow_mut().clear());
    }

    pub(super) fn update(change: impl FnOnce(&mut Control)) {
        CONTROL.with(|control| {
            let mut control = control.borrow_mut();
            let before = control.target();
            change(&mut control);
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

fn update(change: impl FnOnce(&mut Control)) {
    #[cfg(test)]
    fixture::update(change);
    #[cfg(not(test))]
    {
        #[cfg(feature = "test-support")]
        if TEST_RECORDING.with(std::cell::Cell::get) {
            fixture::update(change);
            return;
        }
        held::update(change);
    }
}
