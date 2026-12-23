//! What the machine is playing through, and how loud, as the desktop reads and
//! sets it.
//!
//! The sound server belongs to the machine rather than to this desktop: it is
//! started by the session's own service manager, it runs as the desktop user,
//! and every program SeedDesk launches is handed its address so that a browser
//! and a media player reach the very same server. A shell is one more client of
//! it. So this is not a broker capability and nothing here is privileged — it
//! is one socket in the session's runtime directory, opened by a process
//! already running as the user who owns it, exactly as the tray opens the
//! session buses of the programs it draws icons for.
//!
//! The protocol is PulseAudio's native one, which is the machine's sound
//! interface whichever server is answering: PipeWire ships `pipewire-pulse` to
//! speak it, and the broker addresses applications at
//! `/run/user/<uid>/pulse/native` for that reason. This module speaks it
//! through the shared safe `seeddesk-sound` client rather than duplicating
//! wire framing or peer-credential transport here.
//!
//! Volume follows the default sink. Capture discovery separately follows the
//! exact default source and the exact monitor source declared by that default
//! sink; it never guesses either from a human-readable label.
//!
//! Like the tray, this lives on a thread of its own and the shell never waits
//! for it. The shell reads [`reading`], which is whatever the server last
//! said, and asks for a change with [`ask_for`], which is answered from the
//! same held reading and sent afterwards. A desktop that composed a frame only
//! once a sound server had answered would have made the volume key cost the
//! whole screen.
//!
//! One thing here does carry audio: [`play`] hands the server a short sound of
//! the desktop's own, on a connection and a thread of its own that last exactly
//! as long as the sound does. That is the same protocol and the same socket —
//! one more client of the machine's server, playing at the machine's volume
//! beside everything else it is playing. [`crate::cue`] owns what those sounds
//! are; this owns getting them there.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

#[cfg(not(test))]
use std::os::fd::BorrowedFd;

use anyhow::{bail, Context, Result};
use seeddesk_sound::{
    command::StreamKind,
    connection::HANDSHAKE_TIMEOUT,
    protocol,
    wire::{Payload, Reader, SampleSpec, INVALID_INDEX, NORMAL_VOLUME},
    Client, NonblockingConnection, Packet,
};
use seeddesk_wait::{Interest, Once, Wake};

pub const MAX_CAPTURE_SOURCE_BYTES: usize = 512;

/// Protocol version negotiated without shared-memory/memfd flags: desktop cues are tens of KB
/// written inline over the socket, so no buffer is shared.
const PROTOCOL_VERSION: u32 = protocol::PLAYBACK_VERSION;

/// The minimum protocol version required for playback stream creation, which
/// ends with the format proposals field introduced at version 21.
const PLAYBACK_MIN_VERSION: u32 = protocol::STREAM_FORMATS_VERSION;

const DESKTOP_CLIENT: Client = Client {
    name: "SeedDesk",
    id: "org.seeddesk.Desktop",
    icon: None,
};

/// Subscribed event masks: sinks (external volume changes), sources and capture streams (recording
/// indicator), server (default device changes), and playback streams (ducking theme audio).
const SUBSCRIBE_CAPTURE_SINKS_AND_SERVER: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080;

/// Must stay well below MAX_UNANSWERED_COMMANDS (256) so in-flight per-source queries do not
/// exhaust the command limit.
const MAX_CAPTURE_SOURCES: usize = 64;
/// The most ports this client reads of one device's description. Far above
/// the handful a real device carries, and the bound that keeps a hostile or
/// broken server from filling this thread's memory.
const MAX_SOURCES: usize = 256;
/// The most bytes of a device's own human-readable label this client keeps.
/// It reaches the screen and nothing else; the identifiers a command names a
/// device by are bounded separately by [`MAX_CAPTURE_SOURCE_BYTES`].
pub const MAX_DEVICE_LABEL_BYTES: usize = 256;

/// Count of Pulse playback stream flags before and after the stream name; all are false here, but
/// the exact count is required for the server to frame subsequent fields.
const FLAGS_BEFORE_THE_NAME: usize = 9;
const FLAGS_AFTER_THE_NAME: usize = 7;

/// The largest block of a sound one packet carries. A cue is a few tens of
/// kilobytes altogether; this keeps even that in bites a server is happy to
/// take in one piece.
const MAX_SOUND_PACKET_BYTES: usize = 32 * 1024;

/// How long one short sound is given to reach the server and be played out.
/// Far longer than a cue lasts, and here so that a wedged server costs one
/// thread that gives up rather than one that never does.
#[cfg(not(test))]
const PLAYBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// How many of the desktop's own sounds may be on their way to the server at
/// once.
const MAX_SOUNDS_IN_FLIGHT: usize =
    seeddesk_ui::appearance::theme::sounds::MAX_EVENT_SOUNDS_AT_ONCE;

fn try_claim_sound_slot(in_flight: &AtomicUsize) -> bool {
    in_flight
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |playing| {
            (playing < MAX_SOUNDS_IN_FLIGHT).then_some(playing + 1)
        })
        .is_ok()
}

const SOUND_SERVER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.sound_server");

/// Retry interval for reconnecting to the sound server; never gives up (server may start late or
/// restart) and stays slow (4s) because volume keys wake the thread immediately.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// How loud, as a percentage of the server's own normal volume. A machine
    /// set louder than that reports above a hundred, which is the truth about
    /// it rather than a number to clamp.
    pub percent: u32,
    pub muted: bool,
}

/// The two privacy-distinct capture inputs (mic and monitor). Identifiers are opaque, bounded byte
/// strings passed directly as a single recorder arg—never logged, displayed, or passed to a shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureSources {
    /// Whether this host has completed at least one connection attempt. Before
    /// then absence means "checking", not "unavailable".
    pub server_checked: bool,
    pub server_available: bool,
    pub microphone_known: bool,
    pub system_known: bool,
    pub microphone: Option<Vec<u8>>,
    pub microphone_muted: Option<bool>,
    pub system: Option<Vec<u8>>,
}

/// Current default output sink; `checked` distinguishes "not yet queried" from "no output
/// available".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultOutput {
    pub checked: bool,
    pub available: bool,
    /// The server's own identifier for the sink, which is what a request
    /// naming a device says. Opaque bytes, bounded at the protocol edge.
    pub name: Option<Vec<u8>>,
    /// The label a person reads: the connector the sound is coming out of
    /// where the server names one, and the output's own description
    /// otherwise. Never a log line and never an argument.
    pub label: Option<String>,
    pub reading: Option<Reading>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultInput {
    pub checked: bool,
    pub available: bool,
    pub name: Option<Vec<u8>>,
    pub label: Option<String>,
    pub muted: Option<bool>,
    /// Whether the server's default input is a monitor of an output rather
    /// than a microphone. A desktop must not call that a microphone.
    pub monitor: bool,
}

/// Mic indicator state (`Unsure < Recording` so stronger evidence always wins). Note:
/// `CaptureActivity::default()` means unknown (not quiet); only a missing/refused socket sets
/// `NO_SERVER`, and real mic streams are kept separate from output monitors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MicrophoneDot {
    /// Cannot confirm nothing is recording: server silent/stale, stream reads an undescribed input,
    /// or another observer reports an open/unchecked mic.
    Unsure,
    Recording,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureActivity {
    /// Whether nothing listens at the sound server's address: the last connect
    /// found no socket there, or a socket nobody accepts on.
    pub no_server: bool,
    /// Whether the server has answered about the streams at all. Nothing here
    /// means anything until it has: an empty list this desktop never received
    /// is not proof that nothing is recording.
    pub known: bool,
    /// Whether a recording stream changed after the last list this connection
    /// finished, or the connection may be behind the server while reading an
    /// oversized answer.
    pub changed: bool,
    pub microphone_running: usize,
    pub microphone_corked: usize,
    pub monitor_running: usize,
    pub monitor_corked: usize,
    /// Streams on inputs not yet described, refused by the server, or past `MAX_CAPTURE_SOURCES`;
    /// tracked explicitly rather than guessed.
    pub unclassified_running: usize,
    pub unclassified_corked: usize,
}

impl CaptureActivity {
    pub const NO_SERVER: Self = Self {
        no_server: true,
        known: false,
        changed: false,
        microphone_running: 0,
        microphone_corked: 0,
        monitor_running: 0,
        monitor_corked: 0,
        unclassified_running: 0,
        unclassified_corked: 0,
    };

    #[cfg(any(test, feature = "test-support"))]
    const QUIET: Self = Self {
        no_server: false,
        known: true,
        ..Self::NO_SERVER
    };

    /// Positive recording indicators (ignoring absent/lost server state); only `evidence()` is
    /// remembered across reads, triggers notifications, and renews holds.
    #[must_use]
    pub const fn evidence(&self) -> Option<MicrophoneDot> {
        if self.microphone_running > 0 {
            Some(MicrophoneDot::Recording)
        } else if self.changed || self.unclassified_running > 0 {
            Some(MicrophoneDot::Unsure)
        } else {
            None
        }
    }

    /// Sound server's dot state; `!known && !no_server` yields `Unsure` transiently without being
    /// remembered, ringing, or held.
    #[must_use]
    pub const fn dot(&self) -> Option<MicrophoneDot> {
        match self.evidence() {
            Some(dot) => Some(dot),
            None if !self.known && !self.no_server => Some(MicrophoneDot::Unsure),
            None => None,
        }
    }
}

/// The sound server's latest recording reading together with the strongest
/// recording evidence published since the desktop last took a reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSeen {
    pub activity: CaptureActivity,
    pub evidence: Option<MicrophoneDot>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MicrophoneOutcome {
    #[default]
    Pending,
    Applied {
        label: Option<String>,
        muted: bool,
    },
    Unavailable,
    Failed,
    /// The server's default input changed while the request was in flight, so
    /// what was changed is not what was asked about.
    Changed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SourceStreams {
    running: usize,
    corked: usize,
}

impl SourceStreams {
    fn add(&mut self, corked: bool) {
        if corked {
            self.corked += 1;
        } else {
            self.running += 1;
        }
    }
}

/// Per-source stream counts bounded to `MAX_CAPTURE_SOURCES` distinct inputs (first-seen order);
/// overflow goes to `beyond` and is treated as unclassified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CaptureCounts {
    by_source: BTreeMap<u32, SourceStreams>,
    beyond: SourceStreams,
}

impl CaptureCounts {
    fn add(&mut self, source: u32, corked: bool) {
        if self.by_source.contains_key(&source) || self.by_source.len() < MAX_CAPTURE_SOURCES {
            self.by_source.entry(source).or_default().add(corked);
        } else {
            self.beyond.add(corked);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Input {
    name: Vec<u8>,
    label: Option<String>,
    muted: bool,
    monitor: bool,
}

/// Per-channel volumes are preserved instead of a single scalar so volume adjustments scale
/// proportionally and do not destroy user-configured channel balance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Sink {
    channels: Vec<u32>,
    muted: bool,
    /// The exact monitor source the server declared for this sink. No name
    /// inference is permitted: a similarly named microphone is still a mic.
    monitor: Option<Vec<u8>>,
    name: Option<Vec<u8>>,
    label: Option<String>,
}

impl Sink {
    fn peak(&self) -> u32 {
        protocol::peak(&self.channels)
    }

    fn reading(&self) -> Reading {
        Reading {
            percent: protocol::percent_of(self.peak()),
            muted: self.muted,
        }
    }

    /// Scales all channels by the peak's ratio to preserve balance; if currently at zero (no
    /// ratio), sets all channels uniformly to `percent`.
    fn at(&self, percent: u32) -> Self {
        let channels = if self.channels.is_empty() {
            Vec::new()
        } else {
            protocol::channels_at(&self.channels, percent)
        };
        Self {
            channels,
            muted: self.muted,
            monitor: self.monitor.clone(),
            name: self.name.clone(),
            label: self.label.clone(),
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Last reported default sink; `None` means hide the volume control rather than showing 0%
    /// silence.
    sink: Option<Sink>,
    /// What the shell has asked for and the host has not sent yet. Only the
    /// newest one is kept: a knob turned five notches while the server was
    /// busy means the fifth notch, not five commands.
    wanted: Option<Sink>,
    connected: bool,
    server_checked: bool,
    microphone_known: bool,
    system_known: bool,
    microphone: Option<Vec<u8>>,
    microphone_muted: Option<bool>,
    system: Option<Vec<u8>>,
    /// The default input exactly as the server last described it, whether or
    /// not it is a microphone. `microphone` above deliberately holds only the
    /// microphone case, because a recorder must never be handed a monitor.
    input: Option<Input>,
    input_known: bool,
    /// Which sources are monitors of an output, by the server's own index.
    /// A stream is classified by the source it names, never by that source's
    /// human-readable label.
    monitor_sources: BTreeMap<u32, bool>,
    sources_known: bool,
    capture: Option<CaptureCounts>,
    activity: CaptureActivity,
    /// The strongest recording evidence published since the desktop last took
    /// a reading via [`take_capture_seen`]. Never cleared by a disconnect or a
    /// new connection: evidence from a server that went away is still drawn.
    seen: Option<MicrophoneDot>,
    /// The strongest recording evidence the desktop has already taken or been
    /// rung for since its last reading, bounding rings to at most two between
    /// any two readings.
    announced: Option<MicrophoneDot>,
    /// Whether a `SOURCE_OUTPUT` subscription event arrived after the last
    /// recording list this connection finished.
    changed_by_event: bool,
    /// Whether the connection may be behind the server while reading a full
    /// receive budget or a partial answer larger than one receive.
    behind: bool,
    /// Whether the sound server identified itself as PipeWire's Pulse
    /// interface. Kept across an ended connection during a PipeWire restart;
    /// cleared when a connect finds nothing listening.
    on_pipewire: bool,
    /// A change to the default input's mute the shell has asked for and the
    /// host has not sent yet, with the identity the shell reads its outcome
    /// back under.
    microphone_wanted: Option<(u64, bool)>,
    microphone_request: Option<(u64, MicrophoneOutcome)>,
}

static CAPTURE_CHANGE: OnceLock<fn()> = OnceLock::new();

/// Called with the sound host's mutex held; callback must not block.
pub fn on_capture_change(changed: fn()) {
    let _ = CAPTURE_CHANGE.set(changed);
}

/// Every write of [`Shared::activity`] goes through this setter so no
/// published recording evidence can bypass memory or the desktop doorbell.
fn publish(shared: &mut Shared, activity: CaptureActivity) -> bool {
    shared.activity = activity;
    let evidence = activity.evidence();
    if evidence > shared.seen {
        shared.seen = evidence;
    }
    if shared.seen > shared.announced {
        shared.announced = shared.seen;
        if let Some(changed) = CAPTURE_CHANGE.get() {
            changed();
        }
        true
    } else {
        false
    }
}

fn take_capture_seen_in(shared: &mut Shared) -> CaptureSeen {
    let activity = shared.activity;
    let evidence = shared.seen.max(activity.evidence());
    shared.seen = None;
    shared.announced = evidence;
    CaptureSeen { activity, evidence }
}

struct Host {
    shared: Arc<Mutex<Shared>>,
    wake: Option<Arc<Wake>>,
    started: AtomicBool,
}

static HOST: OnceLock<Host> = OnceLock::new();

fn nudge_host() {
    if let Some(wake) = HOST.get().and_then(|host| host.wake.as_ref()) {
        let _ = wake.wake();
    }
}

/// Starts the sound host thread once for the privilege-dropped `uid`. Without a runtime dir or
/// listening server, `reading()` returns `None` and capture activity stays unknown (or `NO_SERVER`
/// if nothing listens at the socket).
#[cfg(not(test))]
pub fn adopt(uid: u32) {
    join(socket_path(uid));
}

fn socket_path(uid: u32) -> PathBuf {
    seeddesk_sound::socket_path_in(None, None, None, uid)
}

/// Intentional no-op in tests: tests must not touch the host machine's live sound server; protocol
/// tests spin up their own server and others use `stand_in`.
#[cfg(test)]
pub fn adopt(_uid: u32) {}

#[cfg(not(test))]
fn join(socket: PathBuf) {
    // Set `SERVER` before anything below can fail: sound playback opens independent short
    // connections and only needs the socket path even if the host thread fails to start.
    let _ = SERVER.set(socket.clone());
    let host = HOST.get_or_init(|| {
        let wake = match Wake::new() {
            Ok(wake) => Some(Arc::new(wake)),
            Err(error) => {
                eprintln!("sound_host_unavailable error={error:#}");
                None
            }
        };
        let unavailable = wake.is_none();
        Host {
            shared: Arc::new(Mutex::new(Shared::default())),
            wake,
            // Skip starting the host thread without a wake handle so volume keys do not stall on
            // RECONNECT_INTERVAL.
            started: AtomicBool::new(unavailable),
        }
    });
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(wake) = host.wake.as_ref().map(Arc::clone) else {
        return;
    };
    let shared = Arc::clone(&host.shared);
    // A machine with no sound server never shows "no answer yet": its first
    // frame already says there is no server. `adopt` runs while the desktop
    // sets up its session, before it draws, so nothing waits on the thread.
    if std::fs::metadata(&socket).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
        with(&shared, |shared| {
            let _ = publish(shared, CaptureActivity::NO_SERVER);
        });
    }
    let thread_shared = Arc::clone(&shared);
    match std::thread::Builder::new()
        .name("seeddesk-sound".to_owned())
        .spawn(move || run(&socket, &thread_shared, &wake))
    {
        Ok(_) => eprintln!("sound_host_started"),
        Err(error) => {
            // No thread will ever look again, so nothing is known.
            with(&shared, |shared| {
                let _ = publish(shared, CaptureActivity::default());
            });
            eprintln!("sound_host_unstartable error={error:#}");
        }
    }
}

/// Short UI sound in interleaved mono or stereo signed 16-bit PCM at `rate` Hz (built by
/// `crate::cue`).
#[derive(Clone, Debug)]
pub struct Sound {
    pub name: &'static str,
    pub rate: u32,
    pub channels: u8,
    pub samples: Arc<[i16]>,
}

#[cfg(not(test))]
static SERVER: OnceLock<PathBuf> = OnceLock::new();

#[cfg(not(test))]
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

fn render_theme_sound(
    name: &'static str,
    definition: &seeddesk_ui::appearance::theme::sounds::Sound,
    options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
    sample: Option<&seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio>,
    home: Option<&Path>,
) -> Option<Sound> {
    let rendered =
        match definition {
            seeddesk_ui::appearance::theme::sounds::Sound::Sample { asset, .. } => {
                let audio = sample?;
                match audio.load_decoded(home) {
                    Ok(decoded) => {
                        let bank = seeddesk_ui::appearance::theme::sounds::SampleBank::from_entries(
                            [(asset.clone(), decoded)],
                        );
                        definition.render_with_samples(options, Some(&bank))
                    }
                    Err(reason) => {
                        eprintln!("desktop_sound_sample_unavailable name={name} reason={reason}");
                        return None;
                    }
                }
            }
            _ => definition.render_with(options),
        };
    match rendered {
        Ok(Some(rendered)) => Some(Sound {
            name,
            rate: rendered.rate,
            channels: rendered.channels,
            samples: rendered.samples.into(),
        }),
        Ok(None) => None,
        Err(reason) => {
            eprintln!("desktop_sound_invalid name={name} reason={reason}");
            None
        }
    }
}

/// Plays a short UI cue asynchronously on a one-shot thread so key-press callers never block (~0.3s
/// round-trip); returns immediately and treats a missing server as non-fatal.
#[cfg(not(test))]
pub fn play_theme(
    name: &'static str,
    definition: seeddesk_ui::appearance::theme::sounds::Sound,
    options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
) -> bool {
    play_theme_with_sample(name, definition, options, None, None)
}

/// Like [`play_theme`], carrying an optional verified bundle audio reference
/// decoded on the background cue thread rather than the caller thread.
#[cfg(not(test))]
pub fn play_theme_with_sample(
    name: &'static str,
    definition: seeddesk_ui::appearance::theme::sounds::Sound,
    options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
    sample: Option<seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio>,
    home: Option<PathBuf>,
) -> bool {
    #[cfg(feature = "fault-injection")]
    note_sound(name, &definition, options);
    play(name, move || {
        render_theme_sound(name, &definition, options, sample.as_ref(), home.as_deref())
    })
}

/// Records every sound the desktop asks for, whole (its definition, theme and
/// harness clock), for `HeadlessStart::record_sounds`, so the footage recorder
/// can render what a person would have heard. Must run before playback so it
/// happens regardless of sound server presence.
#[cfg(all(not(test), feature = "fault-injection"))]
mod journal {
    use seeddesk_ui::appearance::theme::sounds::{Ambient, BedTarget, RenderOptions, Sound};
    use std::io::Write;

    fn note(entry: impl FnOnce() -> serde_json::Value) {
        let Some(path) = std::env::var_os("SEEDDESK_TEST_SOUNDS_PLAYED") else {
            return;
        };
        let mut line = entry();
        line["wall_nanos"] = u64::try_from(seeddesk_core::clock::wall_since_epoch().as_nanos())
            .unwrap_or(u64::MAX)
            .into();
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()));
        if let Err(error) = written {
            eprintln!(
                "desktop_sound_unrecorded kind={} error={error}",
                line["kind"]
            );
        }
    }

    fn theme() -> String {
        seeddesk_ui::appearance::current()
            .preferences
            .theme
            .as_str()
            .to_owned()
    }

    pub(super) fn note_sound(event: &str, sound: &Sound, options: RenderOptions) {
        note(|| {
            serde_json::json!({
                "kind": "event", "event": event, "theme": theme(), "sound": sound,
                "seed": options.seed, "pan": options.pan,
            })
        });
    }

    pub(crate) fn note_keystroke(event: &str, sound: &Sound) {
        note(|| {
            serde_json::json!({
                "kind": "keystroke", "event": event, "theme": theme(), "sound": sound,
            })
        });
    }

    pub(crate) fn note_bed(ambient: Option<&Ambient>, target: BedTarget) {
        note(|| {
            serde_json::json!({
                "kind": "bed", "theme": theme(), "ambient": ambient, "level": target.level,
                "immediate": target.immediate,
            })
        });
    }
}
#[cfg(all(not(test), feature = "fault-injection"))]
use journal::note_sound;
#[cfg(all(not(test), feature = "fault-injection"))]
pub(crate) use journal::{note_bed, note_keystroke};

#[cfg(not(test))]
fn play(name: &'static str, make_sound: impl FnOnce() -> Option<Sound> + Send + 'static) -> bool {
    #[cfg(feature = "test-support")]
    if TEST_PLAYBACK_ACTIVE.with(std::cell::Cell::get) {
        return make_sound().is_some_and(record_sound);
    }
    let Some(server) = SERVER.get() else {
        eprintln!("desktop_sound_unplayable name={} cause=no_server", name);
        return false;
    };
    if !try_claim_sound_slot(&IN_FLIGHT) {
        eprintln!(
            "desktop_sound_dropped name={} playing={MAX_SOUNDS_IN_FLIGHT}",
            name
        );
        return false;
    }
    let server = server.clone();
    match std::thread::Builder::new()
        .name("seeddesk-sound-cue".to_owned())
        .spawn(move || {
            if let Some(sound) = make_sound() {
                match play_through(&server, sound) {
                    Ok(()) => eprintln!("desktop_sound_played name={name}"),
                    Err(error) => {
                        eprintln!("desktop_sound_unplayed name={name} error={error:#}");
                    }
                }
            }
            IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        }) {
        Ok(_) => true,
        Err(error) => {
            IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
            eprintln!(
                "desktop_sound_unplayable name={} cause=no_thread error={error}",
                name
            );
            false
        }
    }
}

/// Test stub: records cues thread-locally instead of playing through the host machine's live sound
/// server; protocol playback tests run against their own test server.
#[cfg(test)]
pub fn play(sound: Sound) -> bool {
    record_sound(sound)
}

#[cfg(any(test, feature = "test-support"))]
fn record_sound(sound: Sound) -> bool {
    PLAYED.with(|played| played.borrow_mut().push(sound.name));
    RECORDINGS.with(|recordings| recordings.borrow_mut().push(sound));
    true
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PLAYED: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static RECORDINGS: std::cell::RefCell<Vec<Sound>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn play_theme(
    name: &'static str,
    definition: seeddesk_ui::appearance::theme::sounds::Sound,
    options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
) -> bool {
    play_theme_with_sample(name, definition, options, None, None)
}

#[cfg(test)]
pub fn play_theme_with_sample(
    name: &'static str,
    definition: seeddesk_ui::appearance::theme::sounds::Sound,
    options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
    sample: Option<seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio>,
    home: Option<PathBuf>,
) -> bool {
    render_theme_sound(name, &definition, options, sample.as_ref(), home.as_deref())
        .is_some_and(play)
}

#[cfg(any(test, feature = "test-support"))]
pub fn played() -> Vec<&'static str> {
    PLAYED.with(|played| played.borrow().clone())
}

#[cfg(any(test, feature = "test-support"))]
pub fn recordings() -> Vec<Sound> {
    RECORDINGS.with(|recordings| recordings.borrow().clone())
}

#[cfg(not(test))]
fn play_through(server: &Path, sound: Sound) -> Result<()> {
    let deadline = SOUND_SERVER.deadline(PLAYBACK_TIMEOUT);
    let mut connection = open_connection(server)?;
    play_on(&mut connection, sound, deadline)
}

/// Plays a short sound synchronously to completion: creates stream, feeds requested chunks, drains
/// (which both triggers short-stream playback and signals completion), and ignores started/underrun
/// notifications.
fn play_on(connection: &mut NonblockingConnection, sound: Sound, deadline: Instant) -> Result<()> {
    let version = connection.version();
    if version < PLAYBACK_MIN_VERSION {
        bail!(
            "this sound server speaks version {version}, and playing a sound \
             needs {PLAYBACK_MIN_VERSION}"
        );
    }
    let bytes: Vec<u8> = sound
        .samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    let stream = create_playback_stream(connection, &sound, deadline, None)?;
    let bound = SOUND_SERVER.until(deadline);
    let mut written = 0;
    let mut wanted = stream.wanted;
    while written < bytes.len() {
        connection.flush().context("write to the sound server")?;
        if wanted == 0 {
            if !connection.has_queued()
                && (SOUND_SERVER.remaining(deadline).is_zero() || !connection.wait_ready(&bound)?)
            {
                bail!("the sound server stopped taking a sound part way through it");
            }
            wanted = wanted.saturating_add(asked_for_more(connection, stream.channel)?);
            continue;
        }
        let block = wanted
            .min(MAX_SOUND_PACKET_BYTES)
            .min(bytes.len() - written);
        connection.queue_frames(stream.channel, &bytes[written..written + block]);
        written += block;
        wanted -= block;
    }
    let drained = connection.queue(
        protocol::COMMAND_DRAIN_PLAYBACK_STREAM,
        &protocol::by_index(stream.channel),
    )?;
    connection
        .await_answer(drained, &bound)
        .context("play a sound out")?;
    let gone = connection.queue(
        protocol::COMMAND_DELETE_PLAYBACK_STREAM,
        &protocol::by_index(stream.channel),
    )?;
    connection
        .await_answer(gone, &bound)
        .context("let go of a sound it played")?;
    Ok(())
}

/// Continuous 48 kHz stereo stream for theme background beds and keystrokes; uses a short buffer
/// for low keystroke latency and relies on connection drop to tear down the stream.
#[cfg(not(test))]
pub struct Continuous {
    connection: NonblockingConnection,
    channel: u32,
    wanted: usize,
}

/// How far ahead of the speakers the continuous stream is written.
#[cfg(not(test))]
const CONTINUOUS_TARGET_MS: u32 = 60;

#[cfg(not(test))]
impl Continuous {
    pub fn open(name: &'static str) -> Result<Self> {
        let server = SERVER.get().context("no sound server is known yet")?;
        let deadline = SOUND_SERVER.deadline(PLAYBACK_TIMEOUT);
        let mut connection = open_connection(server)?;
        let version = connection.version();
        if version < PLAYBACK_MIN_VERSION {
            bail!(
                "this sound server speaks version {version}, and playing needs {PLAYBACK_MIN_VERSION}"
            );
        }
        let rate = seeddesk_ui::appearance::theme::sounds::STREAM_RATE;
        let sound = Sound {
            name,
            rate,
            channels: 2,
            samples: Arc::from([]),
        };
        let stream = create_playback_stream(
            &mut connection,
            &sound,
            deadline,
            Some(rate / 1_000 * CONTINUOUS_TARGET_MS * 4),
        )?;
        Ok(Self {
            connection,
            channel: stream.channel,
            wanted: stream.wanted,
        })
    }

    pub fn wait_ready_or(&self, extra: BorrowedFd<'_>, timeout: Duration) -> bool {
        self.connection
            .wait_ready_or(extra, &Once::after(timeout))
            .unwrap_or(false)
    }

    /// How many bytes the server has asked for and not been given, after
    /// sending what is queued and reading whatever it said meanwhile.
    pub fn wanted(&mut self) -> Result<usize> {
        self.connection
            .flush()
            .context("write to the sound server")?;
        self.wanted = self
            .wanted
            .saturating_add(asked_for_more(&mut self.connection, self.channel)?);
        Ok(self.wanted)
    }

    pub fn write(&mut self, samples: &[i16]) -> Result<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        for block in bytes.chunks(MAX_SOUND_PACKET_BYTES) {
            self.connection.queue_frames(self.channel, block);
        }
        self.wanted = self.wanted.saturating_sub(bytes.len());
        self.connection.flush().context("write to the sound server")
    }
}

pub fn reading() -> Option<Reading> {
    held(|shared| shared.sink.as_ref().map(Sink::reading))?
}

/// The default microphone and the monitor of the default output sink. Their
/// absence is independent: a machine may have either without the other.
pub fn capture_sources() -> CaptureSources {
    held(|shared| CaptureSources {
        server_checked: shared.server_checked,
        server_available: shared.connected,
        microphone_known: shared.microphone_known,
        system_known: shared.system_known,
        microphone: shared.microphone.clone(),
        microphone_muted: shared.microphone_muted,
        system: shared.system.clone(),
    })
    .unwrap_or_default()
}

/// Atomically snapshots server availability, output presence, and volume reading under one lock so
/// the bar never renders a reading from one state against availability from another.
pub fn default_output() -> DefaultOutput {
    held(|shared| DefaultOutput {
        checked: shared.server_checked,
        available: shared.connected,
        name: shared.sink.as_ref().and_then(|sink| sink.name.clone()),
        label: shared.sink.as_ref().and_then(|sink| sink.label.clone()),
        reading: shared.sink.as_ref().map(Sink::reading),
    })
    .unwrap_or_default()
}

/// The input the server currently calls default, whether or not it is a
/// microphone.
pub fn default_input() -> DefaultInput {
    held(|shared| DefaultInput {
        checked: shared.server_checked,
        available: shared.connected && shared.input_known,
        name: shared.input.as_ref().map(|input| input.name.clone()),
        label: shared.input.as_ref().and_then(|input| input.label.clone()),
        muted: shared.input.as_ref().map(|input| input.muted),
        monitor: shared.input.as_ref().is_some_and(|input| input.monitor),
    })
    .unwrap_or_default()
}

/// Returns current capture activity and clears the latched peak `evidence` since the last call;
/// returns `NO_SERVER` if no sound host exists (disconnects leave activity unknown until a list is
/// read).
pub fn take_capture_seen() -> CaptureSeen {
    held(take_capture_seen_in).unwrap_or(CaptureSeen {
        activity: CaptureActivity::NO_SERVER,
        evidence: None,
    })
}

/// Test-only direct read of the latest [`CaptureActivity`] without consuming
/// remembered evidence. Production code must call [`take_capture_seen`] so no
/// sign of a recording between samples is lost.
#[cfg(any(test, feature = "test-support"))]
pub fn capture_activity() -> CaptureActivity {
    held(|shared| shared.activity).unwrap_or(CaptureActivity::NO_SERVER)
}

pub fn sound_server_on_pipewire() -> bool {
    held(|shared| shared.on_pipewire).unwrap_or(false)
}

static NEXT_MICROPHONE_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Queues a default-input mute request and returns its tracking ID for `microphone_outcome`; unlike
/// speaker volume, no optimistic state is assumed until the server replies.
pub fn ask_for_microphone_mute(muted: bool) -> u64 {
    let request = NEXT_MICROPHONE_REQUEST.fetch_add(1, Ordering::SeqCst);
    let queued = held(|shared| {
        // Fail fast with `Unavailable` when disconnected or no input exists so the UI overlay never
        // hangs waiting for an impossible reply.
        if !shared.connected || shared.input.is_none() {
            shared.microphone_request = Some((request, MicrophoneOutcome::Unavailable));
            return false;
        }
        shared.microphone_wanted = Some((request, muted));
        shared.microphone_request = Some((request, MicrophoneOutcome::Pending));
        true
    })
    .unwrap_or(false);
    if !queued {
        held(|shared| {
            if shared.microphone_request.is_none() {
                shared.microphone_request = Some((request, MicrophoneOutcome::Unavailable));
            }
        });
        return request;
    }
    nudge_host();
    request
}

/// What became of one asked-for microphone mute. A request this host has
/// forgotten — because a newer one replaced it — reads as failed rather than
/// as still pending, so nothing waits forever on an answer nobody holds.
pub fn microphone_outcome(request: u64) -> MicrophoneOutcome {
    held(|shared| match &shared.microphone_request {
        Some((identity, outcome)) if *identity == request => outcome.clone(),
        _ => MicrophoneOutcome::Failed,
    })
    .unwrap_or(MicrophoneOutcome::Unavailable)
}

/// Queues a volume/mute update and optimistically applies it to `shared.sink` for immediate
/// same-frame rendering; overwritten by the server's reply once applied (returns `None` if no
/// server).
pub fn ask_for(percent: u32, muted: bool) -> Option<Reading> {
    let asked = held(|shared| {
        let wanted = Sink {
            muted,
            ..shared.sink.as_ref()?.at(percent)
        };
        shared.sink = Some(wanted.clone());
        shared.wanted = Some(wanted.clone());
        Some(wanted.reading())
    })?;
    if asked.is_some() {
        nudge_host();
    }
    asked
}

#[cfg(not(test))]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    #[cfg(feature = "test-support")]
    if STAND_IN.with(|held| held.borrow().is_some()) {
        return STAND_IN.with(|held| held.borrow_mut().as_mut().map(act));
    }
    let host = HOST.get()?;
    Some(with(&host.shared, act))
}

/// Test isolation: uses thread-local `STAND_IN`, or process-global `HOST` only on the thread that
/// joined it; without `JOINED_HOST` gating, parallel protocol tests mutated the sink mid-frame in
/// unrelated shell tests.
#[cfg(test)]
fn held<T>(act: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    if STAND_IN.with(|held| held.borrow().is_some()) {
        return STAND_IN.with(|held| held.borrow_mut().as_mut().map(act));
    }
    if !JOINED_HOST.with(std::cell::Cell::get) {
        return None;
    }
    let host = HOST.get()?;
    Some(with(&host.shared, act))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static STAND_IN: std::cell::RefCell<Option<Shared>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static JOINED_HOST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Puts a machine of the test's own choosing where the sound server's would
/// be, for the thread that calls it. `None` is a desktop with no sound server
/// at all.
#[cfg(any(test, feature = "test-support"))]
pub fn stand_in(reading: Option<Reading>) {
    STAND_IN.with(|held| {
        *held.borrow_mut() = Some(Shared {
            sink: reading.map(|reading| Sink {
                channels: vec![protocol::volume_of(reading.percent)],
                muted: reading.muted,
                monitor: None,
                name: None,
                label: None,
            }),
            connected: reading.is_some(),
            server_checked: true,
            microphone_known: true,
            system_known: true,
            activity: if reading.is_some() {
                CaptureActivity::QUIET
            } else {
                CaptureActivity::NO_SERVER
            },
            ..Shared::default()
        });
    });
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, Default)]
pub struct StandInMachine {
    pub output: Option<Reading>,
    pub output_label: Option<String>,
    pub output_name: Option<Vec<u8>>,
    pub input: Option<(String, bool, bool)>,
    /// If `None`, defaults to `QUIET` (when `server`) or `NO_SERVER` (when `checked && !server`);
    /// pass `Some(CaptureActivity::default())` to simulate an unknown/disconnected state.
    pub activity: Option<CaptureActivity>,
    /// Whether a sound server is answering at all. A machine with no server
    /// has no output and no input, whatever the fields above say.
    pub server: bool,
    pub checked: bool,
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_machine(machine: &StandInMachine) {
    STAND_IN.with(|held| {
        *held.borrow_mut() = Some(Shared {
            sink: machine.output.map(|reading| Sink {
                channels: vec![protocol::volume_of(reading.percent)],
                muted: reading.muted,
                monitor: None,
                name: machine.output_name.clone(),
                label: machine.output_label.clone(),
            }),
            connected: machine.server,
            server_checked: machine.checked,
            microphone_known: true,
            system_known: true,
            input_known: machine.input.is_some(),
            input: machine.input.as_ref().map(|(label, muted, monitor)| Input {
                name: label.as_bytes().to_vec(),
                label: Some(label.clone()),
                muted: *muted,
                monitor: *monitor,
            }),
            activity: match machine.activity {
                Some(activity) => activity,
                None if machine.server => CaptureActivity::QUIET,
                None if machine.checked => CaptureActivity::NO_SERVER,
                None => CaptureActivity::default(),
            },
            ..Shared::default()
        });
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_microphone_outcome(request: u64, outcome: MicrophoneOutcome) {
    STAND_IN.with(|held| {
        if let Some(shared) = held.borrow_mut().as_mut() {
            shared.microphone_wanted = None;
            shared.microphone_request = Some((request, outcome));
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn microphone_asked_for() -> Option<(u64, bool)> {
    STAND_IN.with(|held| {
        held.borrow()
            .as_ref()
            .and_then(|shared| shared.microphone_wanted)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_capture(sources: CaptureSources) {
    STAND_IN.with(|held| {
        *held.borrow_mut() = Some(Shared {
            connected: sources.server_available,
            server_checked: sources.server_checked,
            microphone_known: sources.microphone_known,
            system_known: sources.system_known,
            microphone: sources.microphone.clone(),
            microphone_muted: sources.microphone_muted,
            system: sources.system,
            input_known: sources.microphone_known,
            input: sources.microphone.map(|name| Input {
                label: String::from_utf8(name.clone()).ok(),
                name,
                muted: sources.microphone_muted.unwrap_or(false),
                monitor: false,
            }),
            activity: if sources.server_available {
                CaptureActivity::QUIET
            } else if sources.server_checked {
                CaptureActivity::NO_SERVER
            } else {
                CaptureActivity::default()
            },
            ..Shared::default()
        });
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_on_pipewire(on_pipewire: bool) {
    STAND_IN.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(shared) = held.as_mut() {
            shared.on_pipewire = on_pipewire;
        } else {
            *held = Some(Shared {
                on_pipewire,
                ..Shared::default()
            });
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn asked_for() -> Option<Reading> {
    STAND_IN.with(|held| {
        held.borrow()
            .as_ref()
            .and_then(|shared| shared.wanted.as_ref())
            .map(Sink::reading)
    })
}

fn with<T>(shared: &Mutex<Shared>, act: impl FnOnce(&mut Shared) -> T) -> T {
    // A thread that panicked while holding this lock left the desktop's idea
    // of the volume behind, not the desktop's state. Reading it is better than
    // taking the whole shell down with it.
    let mut guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    act(&mut guard)
}

#[cfg(not(test))]
fn run(socket: &Path, shared: &Mutex<Shared>, wake: &Wake) {
    let mut announced = false;
    loop {
        let left = match join_server(socket) {
            Ok(connection) => {
                announced = false;
                eprintln!("sound_server_joined");
                if serve(connection, shared, wake).is_err() {
                    eprintln!("sound_server_left class=protocol_or_transport");
                }
                CaptureActivity::default()
            }
            Err(left) => {
                // Log once per outage rather than every 4s retry: running without a sound server is
                // normal and must not spam logs.
                if !announced {
                    announced = true;
                    eprintln!("sound_server_unavailable class=connect");
                }
                with(shared, |shared| shared.server_checked = true);
                left
            }
        };
        // Clear sink state on disconnect to avoid stale volume UI, but leave capture activity
        // unknown—never quiet—unless `connect` specifically found nothing listening.
        with(shared, |shared| server_left(shared, left));
        let _ = seeddesk_wait::ready(wake, Interest::Readable, &Once::after(RECONNECT_INTERVAL));
        let _ = wake.clear();
    }
}

fn server_left(shared: &mut Shared, left: CaptureActivity) {
    shared.sink = None;
    shared.wanted = None;
    shared.connected = false;
    shared.server_checked = true;
    shared.microphone_known = false;
    shared.system_known = false;
    shared.microphone = None;
    shared.microphone_muted = None;
    shared.system = None;
    shared.input = None;
    shared.input_known = false;
    shared.monitor_sources.clear();
    shared.sources_known = false;
    shared.capture = None;
    shared.changed_by_event = false;
    shared.behind = false;
    if left.no_server {
        shared.on_pipewire = false;
    }
    let _ = publish(shared, left);
    // A change nobody carried out is a change that failed. The overlay says so
    // rather than waiting for a server that is gone.
    shared.microphone_wanted = None;
    if let Some((_, outcome)) = shared.microphone_request.as_mut() {
        if *outcome == MicrophoneOutcome::Pending {
            *outcome = MicrophoneOutcome::Failed;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Awaited {
    /// Whether the server identifies itself as PipeWire's Pulse interface.
    ServerInfo,
    SinkInfo,
    SourceInfo,
    /// One source named by the server's own index, asked about because a
    /// stream said it was reading it. The index is carried so an answer is
    /// matched to the source it describes.
    SourceAt(u32),
    CaptureStreams,
    PlaybackStreams,
    MicrophoneMute,
    Acknowledgement,
}

/// Coalesces server queries to at most one in-flight request (`outstanding`); notifications
/// arriving mid-flight set `refresh` instead of flooding a chattering server.
#[derive(Clone, Copy, Debug, Default)]
struct Question {
    refresh: bool,
    outstanding: bool,
    asked_at: u32,
}

impl Question {
    const fn wanted() -> Self {
        Self {
            refresh: true,
            outstanding: false,
            asked_at: 0,
        }
    }

    const fn askable(self) -> bool {
        self.refresh && !self.outstanding
    }

    fn asked(&mut self, tag: u32) {
        self.asked_at = tag;
        self.outstanding = true;
        self.refresh = false;
    }

    fn answered(&mut self, tag: u32) -> bool {
        if self.outstanding && self.asked_at == tag {
            self.outstanding = false;
            return true;
        }
        false
    }
}

/// Event loop for an active connection: keeps at most one sink query in flight and drops replies
/// older than our latest write (`tag < changed_at`) so stale reads never overwrite newer user
/// changes.
fn serve(mut connection: NonblockingConnection, shared: &Mutex<Shared>, wake: &Wake) -> Result<()> {
    // Nothing is known to be playing until the server says so; a connection
    // that ends forgets what it heard.
    crate::theme_audio::other_playback(false);
    let served = serve_joined(&mut connection, shared, wake);
    crate::theme_audio::other_playback(false);
    served
}

fn serve_joined(
    connection: &mut NonblockingConnection,
    shared: &Mutex<Shared>,
    wake: &Wake,
) -> Result<()> {
    let mut pending = Pending::default();
    queue_payload(
        connection,
        &mut pending,
        protocol::COMMAND_SUBSCRIBE,
        Awaited::Acknowledgement,
        &protocol::by_index(SUBSCRIBE_CAPTURE_SINKS_AND_SERVER),
    )?;
    queue_payload(
        connection,
        &mut pending,
        protocol::COMMAND_GET_SERVER_INFO,
        Awaited::ServerInfo,
        &Payload::new(),
    )?;
    with(shared, |shared| {
        shared.connected = true;
        shared.server_checked = true;
        shared.microphone_known = false;
        shared.system_known = false;
        shared.input_known = false;
        shared.sources_known = false;
        // A new connection never counts the previous connection's list, but
        // keeps any unconsumed `seen` evidence so nothing reported before the
        // reconnect is lost.
        shared.capture = None;
        shared.changed_by_event = false;
        shared.behind = false;
        let _ = publish(shared, CaptureActivity::default());
    });
    let mut changed_at = 0;
    let mut sink = Question::wanted();
    let mut source = Question::wanted();
    let mut streams = Question::wanted();
    let mut playback = Question::wanted();
    // In-flight (`classifying`) and refused (`unclassifiable`) source indices; source events
    // invalidate only their own index so unrelated active streams do not flash unclassified.
    let mut classifying: BTreeSet<u32> = BTreeSet::new();
    let mut unclassifiable: BTreeSet<u32> = BTreeSet::new();
    // In-progress `(tag, tally)` accumulators for streaming list replies: items are folded
    // incrementally and published on the closing empty reply; a newer query replaces the tally.
    let mut playback_tally: Option<(u32, usize)> = None;
    let mut capture_tally: Option<(u32, CaptureCounts)> = None;
    // Pending `(request_id, input_name, sent_tag)` mic mute; relies on server FIFO ordering so only
    // a `SourceInfo` requested after `sent_tag` settles it (earlier replies reflect pre-mute
    // state).
    let mut microphone: Option<(u64, Vec<u8>, u32)> = None;
    loop {
        if let Some(wanted) = with(shared, |shared| shared.wanted.take()) {
            changed_at = apply_sink(connection, &mut pending, &wanted)?;
            sink.refresh = true;
        }
        if let Some((request, muted)) = with(shared, |shared| shared.microphone_wanted.take()) {
            let asked_about = with(shared, |shared| {
                shared.input.as_ref().map(|input| input.name.clone())
            });
            match asked_about {
                Some(name) => {
                    let tag = set_microphone_mute(connection, &mut pending, muted)?;
                    microphone = Some((request, name, tag));
                }
                // The input went away between the key and this turn of the
                // loop. Nothing was sent, so nothing is claimed.
                None => with(shared, |shared| {
                    complete_microphone_request(shared, request, MicrophoneOutcome::Unavailable);
                }),
            }
        }
        if sink.askable() {
            let tag = ask_about_the_sink(connection, &mut pending)?;
            sink.asked(tag);
        }
        if source.askable() {
            let tag = ask_about_the_source(connection, &mut pending)?;
            source.asked(tag);
        }
        if streams.askable() {
            let tag = ask_about_the_capture_streams(connection, &mut pending)?;
            streams.asked(tag);
            capture_tally = Some((tag, CaptureCounts::default()));
        }
        if playback.askable() {
            let tag = ask_about_the_playback_streams(connection, &mut pending)?;
            playback.asked(tag);
            playback_tally = Some((tag, 0));
        }
        for index in unclassified_sources(shared, &classifying, &unclassifiable) {
            ask_about_the_source_at(connection, &mut pending, index)?;
            classifying.insert(index);
        }
        connection.flush().context("write to the sound server")?;
        let packets = connection.receive().context("read from the sound server")?;
        let behind = connection.server_may_be_waiting();
        with(shared, |shared| {
            if shared.behind != behind {
                shared.behind = behind;
                recount_capture_activity(shared);
            }
        });
        // The entries this receive decoded come before the replies that close
        // their lists, so they are counted before any packet is handled.
        fold_stream_entries(
            connection.take_stream_entries(),
            &mut playback_tally,
            &mut capture_tally,
        );
        for packet in packets {
            let awaited = pending.take(packet.tag);
            let about_the_server = awaited == Some(Awaited::ServerInfo);
            let about_the_sink = awaited == Some(Awaited::SinkInfo);
            let about_the_source = awaited == Some(Awaited::SourceInfo);
            let about_a_source = match awaited {
                Some(Awaited::SourceAt(index)) => Some(index),
                _ => None,
            };
            let about_the_streams = awaited == Some(Awaited::CaptureStreams);
            let about_the_playback = awaited == Some(Awaited::PlaybackStreams);
            let about_the_microphone = awaited == Some(Awaited::MicrophoneMute);
            if about_the_sink {
                sink.answered(packet.tag);
            }
            if about_the_source {
                source.answered(packet.tag);
            }
            if about_the_streams {
                streams.answered(packet.tag);
            }
            if about_the_playback {
                playback.answered(packet.tag);
            }
            match packet.command {
                protocol::COMMAND_SUBSCRIBE_EVENT => {
                    if let Some(event) = device_sound(&packet) {
                        if let Ok(store) = seeddesk_ui::appearance::Store::for_session() {
                            if let Ok(snapshot) = store.load() {
                                seeddesk_ui::appearance::adopt(snapshot);
                            }
                        }
                        crate::cue::play_event(event);
                    }
                    if about_the_sink_event(&packet) {
                        sink.refresh = true;
                        with(shared, |shared| shared.system_known = false);
                    }
                    if about_the_source_event(&packet) {
                        source.refresh = true;
                        with(shared, |shared| {
                            shared.microphone_known = false;
                            source_event(shared, &packet, &mut classifying, &mut unclassifiable);
                        });
                    }
                    if about_the_capture_streams_event(&packet) {
                        streams.refresh = true;
                    }
                    // Only SOURCE_OUTPUT marks capture stale; SOURCE also fires on monitor sources
                    // when playback toggles.
                    if packet.facility() == Some(protocol::EVENT_FACILITY_SOURCE_OUTPUT) {
                        with(shared, |shared| {
                            shared.changed_by_event = true;
                            recount_capture_activity(shared);
                        });
                    }
                    if about_the_playback_streams_event(&packet) {
                        playback.refresh = true;
                    }
                }
                protocol::COMMAND_REPLY if about_the_server => {
                    let mut reader = Reader::over(&packet.payload);
                    let server = protocol::read_server(&mut reader)
                        .context("read sound server information")?;
                    let on_pipewire = server.package.starts_with("PulseAudio (on PipeWire ");
                    with(shared, |shared| shared.on_pipewire = on_pipewire);
                }
                protocol::COMMAND_REPLY if about_the_sink && packet.tag >= changed_at => {
                    let sink_state = read_sink(&packet.payload, connection.version())?;
                    with(shared, |shared| {
                        // What the shell has asked for and this loop has not
                        // sent yet is newer than anything the server can have
                        // answered about, and must not be drawn over.
                        if shared.wanted.is_none() {
                            shared.system = sink_state.monitor.clone();
                            shared.system_known = true;
                            shared.sink = Some(sink_state);
                        }
                    });
                }
                protocol::COMMAND_REPLY if about_the_source => {
                    let read = read_source(&packet.payload, connection.version())?;
                    with(shared, |shared| {
                        let is_microphone = !read.monitor;
                        shared.microphone = is_microphone.then(|| read.name.clone());
                        shared.microphone_muted = is_microphone.then_some(read.muted);
                        shared.microphone_known = true;
                        shared.input = Some(read);
                        shared.input_known = true;
                    });
                    settle_microphone_request(shared, &mut microphone, packet.tag);
                }
                protocol::COMMAND_REPLY if about_a_source.is_some() => {
                    let index = about_a_source.expect("this arm answered a source question");
                    classifying.remove(&index);
                    let described = read_source(&packet.payload, connection.version())?;
                    with(shared, |shared| {
                        source_described(shared, index, described.monitor);
                    });
                }
                protocol::COMMAND_REPLY if about_the_playback => {
                    if connection.version() < protocol::CORKED_VERSION {
                        bail!(
                            "this sound server does not say whether a playback stream is running"
                        );
                    }
                    let playing = closed_tally(&mut playback_tally, packet.tag).unwrap_or(0);
                    crate::theme_audio::other_playback(playing > 0);
                }
                // A list the server will not give is nothing heard playing.
                protocol::COMMAND_ERROR if about_the_playback => {
                    playback_tally = None;
                    crate::theme_audio::other_playback(false);
                }
                protocol::COMMAND_REPLY if about_the_streams => {
                    // Below this version this desktop cannot tell a running
                    // recording from a stopped one, and refuses rather than
                    // counting every stream as live.
                    if connection.version() < protocol::CORKED_VERSION {
                        bail!("this sound server does not say whether a capture stream is running");
                    }
                    // A closing reply with no tally of its own counted nothing
                    // this desktop can stand behind, so recording stays unknown.
                    match closed_tally(&mut capture_tally, packet.tag) {
                        Some(counts) => with(shared, |shared| {
                            capture_listed(shared, counts, &mut unclassifiable);
                        }),
                        None => with(shared, capture_refused),
                    }
                }
                // The server carried the mute out. What the input reads now is
                // still its answer to give, so the request is settled by the
                // description that follows rather than by this acknowledgement.
                protocol::COMMAND_REPLY if about_the_microphone => {
                    source.refresh = true;
                }
                // `COMMAND_ERROR` on `SinkInfo` means no default sink exists (e.g., all audio
                // devices unplugged), not a broken connection; clear `sink` and wait for server
                // events.
                protocol::COMMAND_ERROR if about_the_sink && packet.tag >= changed_at => {
                    with(shared, |shared| {
                        if shared.wanted.is_none() {
                            shared.sink = None;
                            shared.system = None;
                            shared.system_known = true;
                        }
                    });
                }
                protocol::COMMAND_ERROR if about_the_source => {
                    with(shared, |shared| {
                        shared.microphone = None;
                        shared.microphone_muted = None;
                        shared.microphone_known = true;
                        shared.input = None;
                        shared.input_known = true;
                    });
                    // A server with no default input left has nothing this
                    // request could have changed, but only a description
                    // asked for after the command says so about this one.
                    if microphone
                        .as_ref()
                        .is_some_and(|(_, _, sent)| packet.tag > *sent)
                    {
                        if let Some((request, _, _)) = microphone.take() {
                            with(shared, |shared| {
                                complete_microphone_request(
                                    shared,
                                    request,
                                    MicrophoneOutcome::Unavailable,
                                );
                            });
                        }
                    }
                }
                protocol::COMMAND_ERROR if about_the_microphone => {
                    if let Some((request, _, _)) = microphone.take() {
                        with(shared, |shared| {
                            complete_microphone_request(shared, request, MicrophoneOutcome::Failed);
                        });
                    }
                }
                // Refused source/stream queries are not empty lists: keep capture counts explicitly
                // unknown (or source unclassified) rather than assuming quiet.
                protocol::COMMAND_ERROR if about_a_source.is_some() => {
                    let index = about_a_source.expect("this arm answered a source question");
                    // Record the refusal only if the question was still live;
                    // a `SOURCE` event after it was sent cleared `classifying`
                    // so the input is asked about again instead.
                    if classifying.remove(&index) {
                        with(shared, |shared| {
                            source_refused(shared, index, &mut unclassifiable);
                        });
                    }
                }
                protocol::COMMAND_ERROR if about_the_server => {
                    with(shared, |shared| shared.on_pipewire = false);
                }
                protocol::COMMAND_ERROR if about_the_streams => {
                    capture_tally = None;
                    with(shared, capture_refused);
                }
                // A change this desktop asked for and did not get. The sink is
                // asked about again rather than assumed, so what is on the
                // screen is what the machine really did.
                protocol::COMMAND_ERROR => sink.refresh = true,
                _ => {}
            }
        }
        // Loop immediately (`continue`) if any question became askable during this turn (e.g.,
        // mid-flight notification or error) rather than blocking in the socket wait.
        if sink.askable() || source.askable() || streams.askable() || playback.askable() {
            continue;
        }
        if !unclassified_sources(shared, &classifying, &unclassifiable).is_empty() {
            continue;
        }
        let _ = connection.wait_ready_or(wake.as_fd(), &Once::after(RECONNECT_INTERVAL));
        let _ = wake.clear();
    }
}

fn complete_microphone_request(shared: &mut Shared, request: u64, outcome: MicrophoneOutcome) {
    if let Some((current, pending)) = shared.microphone_request.as_mut() {
        if *current == request && *pending == MicrophoneOutcome::Pending {
            *pending = outcome;
        }
    }
}

/// Settles an in-flight mic mute request from a newly arrived `SourceInfo`; checks input identity
/// so a mid-flight default-input switch reports `Changed` instead of applying to the wrong device.
fn settle_microphone_request(
    shared: &Mutex<Shared>,
    pending: &mut Option<(u64, Vec<u8>, u32)>,
    described_at: u32,
) {
    // A description older than the command describes the machine before it.
    if !pending
        .as_ref()
        .is_some_and(|(_, _, sent)| described_at > *sent)
    {
        return;
    }
    let Some((request, asked_about, _)) = pending.take() else {
        return;
    };
    with(shared, |shared| {
        let outcome = match shared.input.as_ref() {
            None => MicrophoneOutcome::Unavailable,
            Some(input) if input.name != asked_about => MicrophoneOutcome::Changed,
            Some(input) => MicrophoneOutcome::Applied {
                label: input.label.clone(),
                muted: input.muted,
            },
        };
        complete_microphone_request(shared, request, outcome);
    });
}

/// Folds received stream entries into matching `(tag, tally)` accumulators, dropping entries with
/// older tags so superseded queries cannot corrupt newer tallies.
fn fold_stream_entries(
    entries: Vec<(u32, protocol::StreamInfo)>,
    playback: &mut Option<(u32, usize)>,
    capture: &mut Option<(u32, CaptureCounts)>,
) {
    for (tag, stream) in entries {
        match (playback.as_mut(), capture.as_mut()) {
            (Some((asked, playing)), _) if *asked == tag => {
                fold_playback_stream(playing, &stream);
            }
            (_, Some((asked, counts))) if *asked == tag => {
                fold_capture_stream(counts, &stream);
            }
            _ => {}
        }
    }
}

fn closed_tally<T>(tally: &mut Option<(u32, T)>, tag: u32) -> Option<T> {
    match tally.take() {
        Some((asked, counted)) if asked == tag => Some(counted),
        other => {
            *tally = other;
            None
        }
    }
}

/// Commits a completed capture list and prunes `monitor_sources` and `refused` to its keys,
/// bounding both sets to `MAX_CAPTURE_SOURCES` and keeping `unclassified_sources` consistent.
fn capture_listed(shared: &mut Shared, counts: CaptureCounts, refused: &mut BTreeSet<u32>) {
    shared
        .monitor_sources
        .retain(|index, _| counts.by_source.contains_key(index));
    refused.retain(|index| counts.by_source.contains_key(index));
    shared.capture = Some(counts);
    // Ordered connection: a list reply closing after a SOURCE_OUTPUT event already includes it
    // (re-verify on newer PulseAudio/pipewire-pulse).
    shared.changed_by_event = false;
    recount_capture_activity(shared);
}

fn capture_refused(shared: &mut Shared) {
    shared.capture = None;
    shared.changed_by_event = false;
    recount_capture_activity(shared);
}

fn source_described(shared: &mut Shared, index: u32, monitor: bool) {
    if shared
        .capture
        .as_ref()
        .is_some_and(|counts| counts.by_source.contains_key(&index))
    {
        shared.monitor_sources.insert(index, monitor);
    }
    recount_capture_activity(shared);
}

/// Marks a source refused so we do not busy-loop re-querying it until a source event arrives (while
/// still referenced by `capture`); its streams remain unclassified.
fn source_refused(shared: &mut Shared, index: u32, refused: &mut BTreeSet<u32>) {
    if shared
        .capture
        .as_ref()
        .is_some_and(|counts| counts.by_source.contains_key(&index))
    {
        refused.insert(index);
    }
    recount_capture_activity(shared);
}

/// CHANGE/REMOVE keep source classifications; only NEW drops the entry in case the index is reused.
fn source_event(
    shared: &mut Shared,
    packet: &Packet,
    classifying: &mut BTreeSet<u32>,
    unclassifiable: &mut BTreeSet<u32>,
) {
    if packet.facility() != Some(protocol::EVENT_FACILITY_SOURCE) {
        return;
    }
    let Some(index) = packet.event_index() else {
        return;
    };
    unclassifiable.remove(&index);
    classifying.remove(&index);
    if packet.event_type() == Some(protocol::EVENT_TYPE_NEW)
        && shared.monitor_sources.remove(&index).is_some()
    {
        recount_capture_activity(shared);
    }
}

fn unclassified_sources(
    shared: &Mutex<Shared>,
    asking: &BTreeSet<u32>,
    refused: &BTreeSet<u32>,
) -> Vec<u32> {
    with(shared, |shared| unclassified_in(shared, asking, refused))
}

fn unclassified_in(shared: &Shared, asking: &BTreeSet<u32>, refused: &BTreeSet<u32>) -> Vec<u32> {
    let Some(counts) = shared.capture.as_ref() else {
        return Vec::new();
    };
    counts
        .by_source
        .keys()
        .copied()
        .filter(|source| {
            !shared.monitor_sources.contains_key(source)
                && !asking.contains(source)
                && !refused.contains(source)
        })
        .collect()
}

fn recount_capture_activity(shared: &mut Shared) {
    let changed = shared.changed_by_event || shared.behind;
    let Some(counts) = shared.capture.as_ref() else {
        let _ = publish(
            shared,
            CaptureActivity {
                changed,
                ..CaptureActivity::default()
            },
        );
        return;
    };
    let mut activity = CaptureActivity {
        known: true,
        changed,
        ..CaptureActivity::default()
    };
    for (source, streams) in &counts.by_source {
        match shared.monitor_sources.get(source) {
            Some(true) => {
                activity.monitor_running += streams.running;
                activity.monitor_corked += streams.corked;
            }
            Some(false) => {
                activity.microphone_running += streams.running;
                activity.microphone_corked += streams.corked;
            }
            None => {
                activity.unclassified_running += streams.running;
                activity.unclassified_corked += streams.corked;
            }
        }
    }
    // Streams on inputs past the most this client counts by input are on an
    // input it cannot name either.
    activity.unclassified_running += counts.beyond.running;
    activity.unclassified_corked += counts.beyond.corked;
    let _ = publish(shared, activity);
}

/// Joins the server listening on `socket` using the shared safe non-blocking
/// PulseAudio client, bounded by the desktop's sound-server watchdog.
fn open_connection(socket: &Path) -> Result<NonblockingConnection> {
    open_connection_version(socket, PROTOCOL_VERSION)
}

fn open_connection_version(socket: &Path, version: u32) -> Result<NonblockingConnection> {
    let bound = SOUND_SERVER.within(HANDSHAKE_TIMEOUT);
    NonblockingConnection::open(socket, &DESKTOP_CLIENT, version, &bound)
        .with_context(|| format!("connect to the sound server at {}", socket.display()))
}

fn join_server(socket: &Path) -> std::result::Result<NonblockingConnection, CaptureActivity> {
    joined(std::os::unix::net::UnixStream::connect(socket))
}

/// Only `NotFound` or `ConnectionRefused` yields `CaptureActivity::NO_SERVER` (every sandboxed
/// program uses that socket, so nothing can record); permission errors, full-server closes, or
/// handshake timeouts leave activity unknown.
fn joined(
    connected: std::io::Result<std::os::unix::net::UnixStream>,
) -> std::result::Result<NonblockingConnection, CaptureActivity> {
    let stream = connected.map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            CaptureActivity::NO_SERVER
        }
        _ => CaptureActivity::default(),
    })?;
    let bound = SOUND_SERVER.within(HANDSHAKE_TIMEOUT);
    NonblockingConnection::from_stream(stream, &DESKTOP_CLIENT, PROTOCOL_VERSION, &bound)
        .map_err(|_| CaptureActivity::default())
}

/// What each command still waiting for an answer was asking about, oldest
/// first. The server answers in the order it was asked, so an answer is
/// matched by dropping everything asked before it.
#[derive(Default)]
struct Pending(VecDeque<(u32, Awaited)>);

impl Pending {
    fn record(&mut self, tag: u32, awaited: Awaited) {
        self.0.push_back((tag, awaited));
    }

    fn take(&mut self, tag: u32) -> Option<Awaited> {
        let at = self.0.iter().position(|(asked, _)| *asked == tag)?;
        let (_, awaited) = self.0[at];
        self.0.drain(..=at);
        Some(awaited)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Physical output arrival/removal, excluding ordinary volume changes
/// and a sink's companion monitor source (which would sound twice).
fn device_sound(packet: &Packet) -> Option<crate::cue::Event> {
    if packet.command != protocol::COMMAND_SUBSCRIBE_EVENT
        || packet.facility() != Some(protocol::EVENT_FACILITY_SINK)
    {
        return None;
    }
    match packet.event_type()? {
        protocol::EVENT_TYPE_NEW => Some(crate::cue::Event::DeviceConnected),
        protocol::EVENT_TYPE_REMOVE => Some(crate::cue::Event::DeviceRemoved),
        _ => None,
    }
}

/// Whether this notification is about something that can have changed the
/// volume: one of the sinks, or the server's own choice of which sink is
/// the default one.
fn about_the_sink_event(packet: &Packet) -> bool {
    matches!(
        packet.facility(),
        Some(protocol::EVENT_FACILITY_SINK | protocol::EVENT_FACILITY_SERVER)
    )
}

fn about_the_source_event(packet: &Packet) -> bool {
    matches!(
        packet.facility(),
        Some(protocol::EVENT_FACILITY_SOURCE | protocol::EVENT_FACILITY_SERVER)
    )
}

fn about_the_playback_streams_event(packet: &Packet) -> bool {
    packet.facility() == Some(protocol::EVENT_FACILITY_SINK_INPUT)
}

/// Matches capture stream events plus `SOURCE` events, because a stream's source determines its
/// recording kind and removing a source drops its streams.
fn about_the_capture_streams_event(packet: &Packet) -> bool {
    matches!(
        packet.facility(),
        Some(protocol::EVENT_FACILITY_SOURCE_OUTPUT | protocol::EVENT_FACILITY_SOURCE)
    )
}

fn queue_payload(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
    command: u32,
    awaited: Awaited,
    payload: &Payload,
) -> Result<u32> {
    let tag = connection.queue(command, payload)?;
    pending.record(tag, awaited);
    Ok(tag)
}

fn ask_about_the_sink(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
) -> Result<u32> {
    queue_payload(
        connection,
        pending,
        protocol::COMMAND_GET_SINK_INFO,
        Awaited::SinkInfo,
        &protocol::by_name(protocol::DEFAULT_SINK),
    )
}

fn ask_about_the_source(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
) -> Result<u32> {
    queue_payload(
        connection,
        pending,
        protocol::COMMAND_GET_SOURCE_INFO,
        Awaited::SourceInfo,
        &protocol::by_name(protocol::DEFAULT_SOURCE),
    )
}

/// Asks about one source by the server's own index, which is how a stream
/// names the thing it is reading.
fn ask_about_the_source_at(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
    index: u32,
) -> Result<u32> {
    queue_payload(
        connection,
        pending,
        protocol::COMMAND_GET_SOURCE_INFO,
        Awaited::SourceAt(index),
        &protocol::by_index_and_no_name(index),
    )
}

/// Asks for every stream currently reading a source. The connection hands
/// the answer out one stream at a time ([`NonblockingConnection::take_stream_entries`]),
/// followed by an empty reply that closes the list.
fn ask_about_the_capture_streams(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
) -> Result<u32> {
    let tag = connection.queue_stream_list(StreamKind::Recording)?;
    pending.record(tag, Awaited::CaptureStreams);
    Ok(tag)
}

fn ask_about_the_playback_streams(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
) -> Result<u32> {
    let tag = connection.queue_stream_list(StreamKind::Playback)?;
    pending.record(tag, Awaited::PlaybackStreams);
    Ok(tag)
}

/// Mutes or unmutes the server's symbolic default input rather than resolving a source name
/// client-side, which would race default-input changes.
fn set_microphone_mute(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
    muted: bool,
) -> Result<u32> {
    let mut payload = protocol::by_name(protocol::DEFAULT_SOURCE);
    payload.boolean(muted);
    queue_payload(
        connection,
        pending,
        protocol::COMMAND_SET_SOURCE_MUTE,
        Awaited::MicrophoneMute,
        &payload,
    )
}

/// Tells the server to make the default sink `wanted`, and answers with
/// the tag of the last command that took to do it.
fn apply_sink(
    connection: &mut NonblockingConnection,
    pending: &mut Pending,
    wanted: &Sink,
) -> Result<u32> {
    let mut volume_payload = protocol::by_name(protocol::DEFAULT_SINK);
    volume_payload.cvolume(&wanted.channels);
    let volume = queue_payload(
        connection,
        pending,
        protocol::COMMAND_SET_SINK_VOLUME,
        Awaited::Acknowledgement,
        &volume_payload,
    )?;
    let mut mute_payload = protocol::by_name(protocol::DEFAULT_SINK);
    mute_payload.boolean(wanted.muted);
    let mute = queue_payload(
        connection,
        pending,
        protocol::COMMAND_SET_SINK_MUTE,
        Awaited::Acknowledgement,
        &mute_payload,
    )?;
    Ok(volume.max(mute))
}

/// Creates a PulseAudio playback stream (fields in protocol order); `target` requests that many
/// buffered bytes ahead for low-latency continuous streams, while `None` leaves buffer sizing to
/// the server for one-shots.
fn create_playback_stream(
    connection: &mut NonblockingConnection,
    sound: &Sound,
    deadline: Instant,
    target: Option<u32>,
) -> Result<Stream> {
    let positions: &[u8] = match sound.channels {
        1 => &[protocol::CHANNEL_POSITION_MONO],
        2 => &protocol::CHANNEL_POSITIONS_STEREO,
        _ => bail!("an event sound must have one or two channels"),
    };
    let mut payload = Payload::new();
    payload.sample_spec(SampleSpec {
        format: protocol::SAMPLE_FORMAT_S16LE,
        channels: sound.channels,
        rate: sound.rate,
    });
    payload.channel_map(positions);
    // Whichever output the machine is playing through, named neither by index
    // nor by name: the server's own default is where everything else this
    // desktop launched is playing.
    payload.u32(INVALID_INDEX);
    payload.no_string();
    payload.u32(protocol::SERVER_CHOSEN);
    // Not corked: this sound is wanted now, not when something else says so.
    payload.boolean(false);
    // Leave prefill/buffer to server for one-shots: starting before buffering can hang drain.
    payload.u32(target.unwrap_or(protocol::SERVER_CHOSEN));
    payload.u32(protocol::SERVER_CHOSEN);
    payload.u32(target.map_or(protocol::SERVER_CHOSEN, |bytes| bytes / 3));
    // In step with no other stream.
    payload.u32(0);
    // At the machine's own volume, which is what makes the volume keys work
    // on this sound as on everything else.
    payload.cvolume(&[NORMAL_VOLUME; 2][..usize::from(sound.channels)]);
    for _ in 0..FLAGS_BEFORE_THE_NAME {
        payload.boolean(false);
    }
    payload.open_property_list();
    payload.property("application.name", "SeedDesk");
    payload.property("media.name", sound.name);
    payload.property("media.role", "event");
    payload.close_property_list();
    for _ in 0..FLAGS_AFTER_THE_NAME {
        payload.boolean(false);
    }
    // No other format is proposed: the samples above are the offer.
    payload.u8(0);

    let tag = connection.queue(protocol::COMMAND_CREATE_PLAYBACK_STREAM, &payload)?;
    let bound = SOUND_SERVER.until(deadline);
    let answer = connection
        .await_answer(tag, &bound)
        .context("make a stream for a sound")?;
    let mut reader = Reader::over(&answer.payload);
    let channel = reader
        .u32()
        .context("the sound server made a stream without naming it")?;
    reader.u32().context("the stream's place among the sinks")?;
    let wanted = reader
        .u32()
        .context("the sound server never said how much of the sound it would take")?;
    // Fields up to here exist in all supported protocol versions; the negotiated buffer and sample
    // format follow, and the sample format is verified because a mismatch plays as noise.
    for what in [
        "how much it will hold",
        "the buffer",
        "the prefill",
        "the bite",
    ] {
        reader
            .u32()
            .with_context(|| format!("the stream's {what}"))?;
    }
    let given = reader
        .sample_spec()
        .context("the samples the sound server says the stream carries")?;
    let expected = SampleSpec {
        format: protocol::SAMPLE_FORMAT_S16LE,
        channels: sound.channels,
        rate: sound.rate,
    };
    if given != expected {
        bail!(
            "the sound server made a stream carrying format {} in {} channels at {} rather \
             than the sound it was handed",
            given.format,
            given.channels,
            given.rate
        );
    }
    Ok(Stream {
        channel,
        wanted: usize::try_from(wanted).unwrap_or(usize::MAX),
    })
}

/// Returns total requested sample bytes since the last poll; stream-started and underrun
/// notifications are intentionally ignored.
fn asked_for_more(connection: &mut NonblockingConnection, channel: u32) -> Result<usize> {
    let mut more = 0_usize;
    for packet in connection.receive().context("read from the sound server")? {
        if packet.command != protocol::COMMAND_REQUEST {
            continue;
        }
        let mut reader = Reader::over(&packet.payload);
        let named = reader
            .u32()
            .context("the sound server asked for more of no stream")?;
        let bytes = reader
            .u32()
            .context("the sound server asked for an unstated amount")?;
        if named == channel {
            more = more.saturating_add(usize::try_from(bytes).unwrap_or(usize::MAX));
        }
    }
    Ok(more)
}

struct DevicePrefix {
    name: Option<Vec<u8>>,
    channels: Vec<u32>,
    muted: bool,
    monitor_index: u32,
    monitor_name: Option<Vec<u8>>,
    label: Option<String>,
}

/// Reads the version-stable front of a sink or source description through `monitor_name`; later
/// fields vary by protocol version, so active-port parsing falls back to the device description on
/// failure.
fn read_device_prefix(payload: &[u8], version: u32, kind: &str) -> Result<DevicePrefix> {
    let mut reader = Reader::over(payload);
    reader.u32().with_context(|| format!("{kind} index"))?;
    let name = reader
        .string_bytes()
        .with_context(|| format!("{kind} name"))?
        .map(<[u8]>::to_vec);
    let description = reader
        .string_bytes()
        .with_context(|| format!("{kind} description"))?
        .and_then(bounded_label);
    reader
        .sample_spec()
        .with_context(|| format!("{kind} sample specification"))?;
    reader
        .channel_map()
        .with_context(|| format!("{kind} channel map"))?;
    reader
        .u32()
        .with_context(|| format!("{kind} owning module"))?;
    let channels = reader.cvolume().with_context(|| format!("{kind} volume"))?;
    let muted = reader.boolean().with_context(|| format!("{kind} mute"))?;
    let monitor_index = reader
        .u32()
        .with_context(|| format!("{kind} monitor index"))?;
    let monitor_name = reader
        .string_bytes()
        .with_context(|| format!("{kind} monitor name"))?
        .map(<[u8]>::to_vec);
    let label = active_port_label(&mut reader, version).or(description);
    Ok(DevicePrefix {
        name,
        channels,
        muted,
        monitor_index,
        monitor_name,
        label,
    })
}

fn read_sink(payload: &[u8], version: u32) -> Result<Sink> {
    let device = read_device_prefix(payload, version, "sink")?;
    let monitor = if device.monitor_index == INVALID_INDEX {
        None
    } else {
        let monitor = device
            .monitor_name
            .context("sink monitor source has no name")?;
        if monitor.len() > MAX_CAPTURE_SOURCE_BYTES {
            bail!("sink monitor source name is too long");
        }
        Some(monitor)
    };
    Ok(Sink {
        channels: device.channels,
        muted: device.muted,
        monitor,
        name: device
            .name
            .filter(|name| name.len() <= MAX_CAPTURE_SOURCE_BYTES),
        label: device.label,
    })
}

/// Extracts the active port label using the negotiated `version` to walk version-dependent fields
/// exactly; returns `None` rather than failing so port-parsing issues never block volume readings.
fn active_port_label(reader: &mut Reader<'_>, version: u32) -> Option<String> {
    if version < protocol::PORT_VERSION {
        return None;
    }
    let mut attempt = || -> Result<Option<String>> {
        reader.usec()?;
        reader.string_bytes()?;
        reader.u32()?;
        if version >= protocol::PROPERTY_LIST_VERSION {
            reader.property_list()?;
            reader.usec()?;
        }
        if version >= protocol::CARD_VERSION {
            reader.volume()?;
            reader.u32()?;
            reader.u32()?;
            reader.u32()?;
        }
        let ports = reader.u32()?;
        if ports as usize > MAX_SOURCES {
            bail!("a device states more ports than a machine has");
        }
        let mut described = Vec::new();
        for _ in 0..ports {
            let name = reader.string_bytes()?.map(<[u8]>::to_vec);
            let description = reader.string_bytes()?.and_then(bounded_label);
            reader.u32()?;
            if version >= protocol::PORT_AVAILABILITY_VERSION {
                reader.u32()?;
            }
            if version >= protocol::PORT_GROUP_VERSION {
                reader.string_bytes()?;
                reader.u32()?;
            }
            described.push((name, description));
        }
        let active = reader.string_bytes()?.map(<[u8]>::to_vec);
        Ok(active.and_then(|active| {
            described
                .into_iter()
                .find(|(name, _)| name.as_ref() == Some(&active))
                .and_then(|(_, description)| description)
        }))
    };
    attempt().ok().flatten()
}

/// One human-readable device label, cut to the room a bar tooltip has.
pub fn bounded_label(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut label = String::new();
    for character in text.chars().filter(|character| !character.is_control()) {
        if label.len() + character.len_utf8() > MAX_DEVICE_LABEL_BYTES {
            break;
        }
        label.push(character);
    }
    (!label.trim().is_empty()).then_some(label)
}

fn read_source(payload: &[u8], version: u32) -> Result<Input> {
    let device = read_device_prefix(payload, version, "source")?;
    let name = device.name.context("default source has no name")?;
    if name.len() > MAX_CAPTURE_SOURCE_BYTES {
        bail!("default source name is too long");
    }
    Ok(Input {
        name,
        label: device.label,
        muted: device.muted,
        monitor: device.monitor_index != INVALID_INDEX,
    })
}

/// Counts a capture stream against its source (running or corked) without retaining other stream
/// metadata; sources past `MAX_CAPTURE_SOURCES` fold into unknown input.
fn fold_capture_stream(counts: &mut CaptureCounts, stream: &protocol::StreamInfo) {
    counts.add(stream.device, stream.corked);
}

/// Counts audible non-event playback streams (excluding notification blips, including this
/// desktop's own) without retaining stream details.
fn fold_playback_stream(playing: &mut usize, stream: &protocol::StreamInfo) {
    if !stream.muted && !stream.corked && stream.property("media.role") != Some("event") {
        *playing += 1;
    }
}

/// One stream the server made to play one sound on: the channel its samples
/// travel on, and how much of them the server said it would take to begin
/// with.
struct Stream {
    channel: u32,
    wanted: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_sound::{
        connection::{MAX_PACKET_BYTES, RECEIVE_BYTES},
        wire::HEADER_BYTES,
    };
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;

    fn server_packet(command: u32, tag: u32, arguments: &Payload) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(command);
        payload.u32(tag);
        payload.append(arguments);
        payload.framed()
    }

    fn connected_pair() -> (NonblockingConnection, UnixStream) {
        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        let mut version = Payload::new();
        version.u32(PROTOCOL_VERSION);
        server
            .write_all(&server_packet(protocol::COMMAND_REPLY, 0, &version))
            .unwrap();
        server
            .write_all(&server_packet(protocol::COMMAND_REPLY, 1, &Payload::new()))
            .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
        let connection =
            NonblockingConnection::from_stream(client, &DESKTOP_CLIENT, PROTOCOL_VERSION, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .expect("nonblocking handshake");
        server.set_nonblocking(true).unwrap();
        let mut sink = [0u8; 4096];
        while server.read(&mut sink).is_ok_and(|n| n > 0) {}
        server.set_nonblocking(false).unwrap();
        (connection, server)
    }

    fn reply_frame(tag: u32, length: usize) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(protocol::COMMAND_REPLY);
        payload.u32(tag);
        let padding = length.saturating_sub(payload.bytes().len());
        payload.raw(&vec![0u8; padding]);
        payload.framed()
    }

    #[test]
    fn receive_refuses_an_oversized_header_before_draining_its_body() {
        let (mut connection, mut server) = connected_pair();
        let mut header = seeddesk_sound::wire::header(0, seeddesk_sound::wire::CONTROL_CHANNEL);
        header[..4].copy_from_slice(&((MAX_PACKET_BYTES + 1) as u32).to_be_bytes());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let written_before_close = std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                server.write_all(&header).unwrap();
                ready_tx.send(()).unwrap();
                let chunk = [0u8; 16 * 1024];
                let mut sent = 0_usize;
                while sent < MAX_PACKET_BYTES + 1 {
                    match server.write(&chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => sent += n,
                    }
                }
                sent
            });
            ready_rx.recv().unwrap();
            let error = connection
                .receive()
                .expect_err("oversized header must be refused immediately");
            assert_eq!(error.kind(), ErrorKind::InvalidData);
            drop(connection);
            writer.join().unwrap()
        });
        assert!(
            written_before_close < MAX_PACKET_BYTES + 1,
            "receive drained the full oversized body ({written_before_close} bytes) instead of stopping at the header"
        );
    }

    #[test]
    fn receive_yields_at_its_byte_budget_and_resumes_in_order() {
        const COUNT: u32 = 4_000;
        let frame_bytes = reply_frame(0, 10).len();
        let bytes: Vec<u8> = (0..COUNT).flat_map(|tag| reply_frame(tag, 10)).collect();
        // Pre-stage strictly more than RECEIVE_BYTES before the first receive so
        // the first call is deterministically guaranteed to hit the byte budget.
        let prestage = (RECEIVE_BYTES + frame_bytes * 64).min(bytes.len());
        let (mut connection, mut server) = connected_pair();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let (staged_tx, staged_rx) = std::sync::mpsc::channel::<()>();
        let mut tags = Vec::with_capacity(COUNT as usize);
        let mut batches = 0_usize;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                server.write_all(&bytes[..prestage]).unwrap();
                staged_tx.send(()).unwrap();
                server.write_all(&bytes[prestage..]).unwrap();
            });
            staged_rx.recv().unwrap();
            let first = connection.receive().unwrap();
            assert!(
                !first.is_empty() && first.len() <= RECEIVE_BYTES / frame_bytes + 2,
                "first batch must yield at the byte budget, got {} frames",
                first.len()
            );
            assert!(
                first.len() < prestage / frame_bytes,
                "first batch consumed the entire staged buffer instead of yielding at RECEIVE_BYTES"
            );
            tags.extend(first.into_iter().map(|packet| packet.tag));
            batches += 1;
            while tags.len() < COUNT as usize {
                let batch = connection.receive().unwrap();
                assert!(batch.len() <= RECEIVE_BYTES / frame_bytes + 2);
                if batch.is_empty() {
                    assert!(connection.wait_ready(&bound).unwrap());
                } else {
                    tags.extend(batch.into_iter().map(|packet| packet.tag));
                    batches += 1;
                }
            }
        });
        assert!(batches > 1);
        assert_eq!(tags, (0..COUNT).collect::<Vec<_>>());
    }

    #[test]
    fn receive_assembles_the_maximum_frame_and_preserves_matching_and_eof() {
        let (mut connection, mut server) = connected_pair();
        let mut pending = Pending::default();
        let older = queue_payload(
            &mut connection,
            &mut pending,
            protocol::COMMAND_GET_SINK_INFO,
            Awaited::Acknowledgement,
            &protocol::by_name(protocol::DEFAULT_SINK),
        )
        .unwrap();
        let target = queue_payload(
            &mut connection,
            &mut pending,
            protocol::COMMAND_GET_SINK_INFO,
            Awaited::Acknowledgement,
            &protocol::by_name(protocol::DEFAULT_SINK),
        )
        .unwrap();
        assert!(older < target);
        connection.flush().unwrap();
        // Drain the two queued requests from the server end so dropping the
        // peer socket signals clean EOF rather than ECONNRESET.
        server.set_nonblocking(true).unwrap();
        let mut sink = [0u8; 4096];
        while server.read(&mut sink).is_ok_and(|n| n > 0) {}
        server.set_nonblocking(false).unwrap();
        let frame = reply_frame(target, MAX_PACKET_BYTES);
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let (close_tx, close_rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                server.write_all(&frame).unwrap();
                let _ = close_rx.recv();
                drop(server);
            });
            let mut packets = Vec::new();
            while packets.is_empty() {
                packets.extend(connection.receive().unwrap());
                if packets.is_empty() {
                    assert!(connection.wait_ready(&bound).unwrap());
                }
            }
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].tag, target);
            assert_eq!(pending.take(packets[0].tag), Some(Awaited::Acknowledgement));
            assert!(pending.is_empty());
            assert!(connection.receive().unwrap().is_empty());
            drop(close_tx);
            assert!(connection.wait_ready(&bound).unwrap());
            let error = match connection.receive() {
                Err(error) => error,
                Ok(_) => panic!("EOF must fail the connection"),
            };
            assert!(error.to_string().contains("closed"));
        });
    }

    const PRIVATE_SERVER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/private_pulse_server.py"
    ));

    static TEST_SERVER_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    /// Keep private sound socket paths well outside the compact numeric-X11
    /// address length band while staying far below `sockaddr_un`'s path limit.
    fn test_server_directory() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("seeddesk-shell-sound-test-")
            .tempdir()
            .expect("a directory to keep the server in")
    }

    fn readiness_announced(message: &[u8]) -> bool {
        message
            .split(|byte| *byte == b'\n')
            .any(|line| line == b"READY=1")
    }

    /// Generous timeout (30s) for test server startup and client replies so loaded machines finish
    /// rather than flake.
    const TEST_TIMEOUT: Duration = Duration::from_secs(30);

    /// Exactly what a PulseAudio 16.1 server answered `GET_SINK_INFO` with,
    /// captured off the socket of a running one: a two-channel sink at full
    /// volume, unmuted.
    const PULSEAUDIO_SINK_INFO: &[u8] = &[
        0x4c, 0x00, 0x00, 0x00, 0x00, // sink index 0
        0x74, b't', b'e', b's', b't', 0x00, // name
        0x74, b'N', b'u', b'l', b'l', b' ', b'O', b'u', b't', b'p', b'u', b't',
        0x00, // description
        0x61, 0x03, 0x02, 0x00, 0x00, 0xac, 0x44, // s16le, 2 channels, 44100 Hz
        0x6d, 0x02, 0x01, 0x02, // front left, front right
        0x4c, 0x00, 0x00, 0x00, 0x00, // owning module
        0x76, 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, // both channels at 65536
        0x30, // not muted
        // The monitor source is part of the privacy-sensitive capture-source
        // answer. Everything after its name is deliberately left unread.
        0x4c, 0x00, 0x00, 0x00, 0x00, 0x74, b't', b'e', b's', b't', 0x00,
    ];

    /// PipeWire `GET_SINK_INFO` capture (2 channels at 29491 of 65536, muted); kept alongside the
    /// PulseAudio fixture to cover differing field values.
    const PIPEWIRE_SINK_INFO: &[u8] = &[
        0x4c, 0x00, 0x00, 0x00, 0x25, // sink index 37
        0x74, b't', b'e', b's', b't', 0x00, // name
        0x74, b't', b'e', b's', b't', b' ', b'A', b'u', b'd', b'i', b'o', b'/', b'S', b'i', b'n',
        b'k', b' ', b's', b'i', b'n', b'k', 0x00, // description
        0x61, 0x05, 0x02, 0x00, 0x00, 0xbb, 0x80, // float32le, 2 channels, 48000 Hz
        0x6d, 0x02, 0x01, 0x02, // front left, front right
        0x4c, 0x20, 0x00, 0x00, 0x01, // owning module
        0x76, 0x02, 0x00, 0x00, 0x73, 0x33, 0x00, 0x00, 0x73, 0x33, // both channels at 29491
        0x31, // muted
        0x4c, 0x00, 0x00, 0x00, 0x25, // monitor source index
        0x74, b't', b'e', b's', b't', b'.', b'm', b'o', b'n', b'i', b't', b'o', b'r', 0x00,
    ];

    #[test]
    fn a_real_servers_answer_reads_as_the_sink_it_describes() {
        let sink = read_sink(PULSEAUDIO_SINK_INFO, PROTOCOL_VERSION).expect("a real answer parses");
        assert_eq!(sink.channels, vec![65536, 65536]);
        assert!(!sink.muted);
        assert_eq!(sink.monitor.as_deref(), Some(b"test".as_slice()));
        assert_eq!(
            sink.reading(),
            Reading {
                percent: 100,
                muted: false
            }
        );

        let sink = read_sink(PIPEWIRE_SINK_INFO, PROTOCOL_VERSION).expect("a real answer parses");
        assert_eq!(sink.channels, vec![29491, 29491]);
        assert!(sink.muted);
        assert_eq!(sink.monitor.as_deref(), Some(b"test.monitor".as_slice()));
        assert_eq!(
            sink.reading(),
            Reading {
                percent: 45,
                muted: true
            }
        );
    }

    fn source_description(name: &str, monitor_of_sink: u32, muted: bool) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(9);
        payload.string(name);
        payload.string("Synthetic source");
        payload.sample_spec(SampleSpec {
            format: protocol::SAMPLE_FORMAT_S16LE,
            channels: 1,
            rate: 48_000,
        });
        payload.channel_map(&[1]);
        payload.u32(2);
        payload.cvolume(&[NORMAL_VOLUME]);
        payload.boolean(muted);
        payload.u32(monitor_of_sink);
        if monitor_of_sink == INVALID_INDEX {
            payload.no_string();
        } else {
            payload.string("synthetic-output");
        }
        payload.bytes().to_vec()
    }

    #[test]
    fn a_default_monitor_source_is_never_reported_as_a_microphone() {
        let microphone = read_source(
            &source_description("synthetic-mic", INVALID_INDEX, true),
            PROTOCOL_VERSION,
        )
        .expect("a default hardware source is described");
        assert_eq!(microphone.name, b"synthetic-mic");
        assert!(!microphone.monitor);
        assert!(microphone.muted, "the server's microphone mute is retained");
        assert_eq!(microphone.label.as_deref(), Some("Synthetic source"));

        let monitor = read_source(
            &source_description("synthetic-output.monitor", 4, false),
            PROTOCOL_VERSION,
        )
        .expect("a default monitor source is described");
        assert_eq!(monitor.name, b"synthetic-output.monitor");
        assert!(
            monitor.monitor,
            "the exact monitor relationship, not a similar-looking name, prevents crossover"
        );
    }

    /// How much of that answer this client requires: through the exact monitor
    /// source name, and no version-dependent metadata after it.
    const PULSEAUDIO_SINK_PREFIX_BYTES: usize = PULSEAUDIO_SINK_INFO.len();

    /// Refusing truncated or malformed sink descriptions forces a clean reconnect rather than
    /// risking misparsed state.
    #[test]
    fn a_description_that_makes_no_sense_is_refused() {
        assert!(
            read_sink(
                &PULSEAUDIO_SINK_INFO[..PULSEAUDIO_SINK_PREFIX_BYTES],
                PROTOCOL_VERSION
            )
            .is_ok(),
            "the prefix this reads is exactly the description through the monitor source"
        );
        for length in 0..PULSEAUDIO_SINK_PREFIX_BYTES {
            let truncated = &PULSEAUDIO_SINK_INFO[..length];
            assert!(
                read_sink(truncated, PROTOCOL_VERSION).is_err(),
                "a description cut to {length} bytes was read as a sink"
            );
        }
        let mut wrong = PULSEAUDIO_SINK_INFO.to_vec();
        wrong[0] = b't'; // string tag where u32 index belongs
        assert!(read_sink(&wrong, PROTOCOL_VERSION).is_err());
    }

    /// Guards against settling a microphone mute request against an older in-flight description,
    /// which would falsely report the mic as still open after muting.
    #[test]
    fn a_microphone_answer_is_read_only_out_of_a_description_newer_than_its_command() {
        let shared = Mutex::new(Shared {
            input: Some(Input {
                name: b"mic".to_vec(),
                label: Some("USB microphone".to_owned()),
                muted: true,
                monitor: false,
            }),
            input_known: true,
            connected: true,
            microphone_request: Some((3, MicrophoneOutcome::Pending)),
            ..Shared::default()
        });
        // The command went out under tag 7.
        let mut pending = Some((3, b"mic".to_vec(), 7));
        settle_microphone_request(&shared, &mut pending, 5);
        assert!(pending.is_some(), "an older description settles nothing");
        assert_eq!(
            with(&shared, |shared| shared.microphone_request.clone()),
            Some((3, MicrophoneOutcome::Pending))
        );

        settle_microphone_request(&shared, &mut pending, 9);
        assert!(pending.is_none());
        assert_eq!(
            with(&shared, |shared| shared.microphone_request.clone()),
            Some((
                3,
                MicrophoneOutcome::Applied {
                    label: Some("USB microphone".to_owned()),
                    muted: true,
                }
            ))
        );
    }

    /// The server choosing a different default input while the request is in
    /// flight is reported as exactly that, never as a mute somebody asked for
    /// on a device they were not looking at.
    #[test]
    fn a_default_input_that_changed_under_the_request_is_reported_as_a_change() {
        let shared = Mutex::new(Shared {
            input: Some(Input {
                name: b"other".to_vec(),
                label: Some("Webcam".to_owned()),
                muted: false,
                monitor: false,
            }),
            input_known: true,
            connected: true,
            microphone_request: Some((4, MicrophoneOutcome::Pending)),
            ..Shared::default()
        });
        let mut pending = Some((4, b"mic".to_vec(), 1));
        settle_microphone_request(&shared, &mut pending, 2);
        assert_eq!(
            with(&shared, |shared| shared.microphone_request.clone()),
            Some((4, MicrophoneOutcome::Changed))
        );
    }

    #[test]
    fn an_older_microphone_completion_preserves_a_newer_queued_request() {
        let shared = Mutex::new(Shared {
            input: Some(Input {
                name: b"mic".to_vec(),
                label: Some("USB microphone".to_owned()),
                muted: true,
                monitor: false,
            }),
            microphone_request: Some((4, MicrophoneOutcome::Pending)),
            microphone_wanted: Some((4, false)),
            ..Shared::default()
        });
        let mut pending = Some((3, b"mic".to_vec(), 7));
        settle_microphone_request(&shared, &mut pending, 9);
        assert!(pending.is_none(), "the older in-flight request is retired");
        with(&shared, |shared| {
            assert_eq!(
                shared.microphone_request,
                Some((4, MicrophoneOutcome::Pending))
            );
            assert_eq!(shared.microphone_wanted, Some((4, false)));
            complete_microphone_request(shared, 3, MicrophoneOutcome::Unavailable);
            complete_microphone_request(shared, 3, MicrophoneOutcome::Failed);
            assert_eq!(
                shared.microphone_request,
                Some((4, MicrophoneOutcome::Pending))
            );
            assert_eq!(shared.microphone_wanted, Some((4, false)));
            complete_microphone_request(shared, 4, MicrophoneOutcome::Failed);
            assert_eq!(
                shared.microphone_request,
                Some((4, MicrophoneOutcome::Failed))
            );
            complete_microphone_request(shared, 4, MicrophoneOutcome::Unavailable);
            assert_eq!(
                shared.microphone_request,
                Some((4, MicrophoneOutcome::Failed)),
                "a completed request stays completed"
            );
        });
    }

    fn counted(by_source: &[(u32, usize, usize)], beyond: (usize, usize)) -> CaptureCounts {
        CaptureCounts {
            by_source: by_source
                .iter()
                .map(|&(source, running, corked)| (source, SourceStreams { running, corked }))
                .collect(),
            beyond: SourceStreams {
                running: beyond.0,
                corked: beyond.1,
            },
        }
    }

    #[test]
    fn capture_streams_are_counted_against_the_sources_they_name() {
        let mut shared = Shared {
            capture: Some(counted(
                &[(1, 1, 1), (2, 1, 0), (9, 1, 0), (10, 0, 1)],
                (0, 0),
            )),
            ..Shared::default()
        };
        shared.monitor_sources.insert(1, false);
        shared.monitor_sources.insert(2, true);
        recount_capture_activity(&mut shared);
        let expected = CaptureActivity {
            no_server: false,
            known: true,
            changed: false,
            microphone_running: 1,
            microphone_corked: 1,
            monitor_running: 1,
            monitor_corked: 0,
            unclassified_running: 1,
            unclassified_corked: 1,
        };
        assert_eq!(shared.activity, expected);

        // Streams on inputs past the most this client counts by input are
        // streams on an unknown input.
        shared.capture = Some(counted(
            &[(1, 1, 1), (2, 1, 0), (9, 1, 0), (10, 0, 1)],
            (2, 0),
        ));
        recount_capture_activity(&mut shared);
        assert_eq!(
            shared.activity,
            CaptureActivity {
                unclassified_running: 3,
                ..expected
            }
        );

        // A machine this desktop has not been told about at all is explicitly
        // unknown rather than quietly silent.
        shared.capture = None;
        recount_capture_activity(&mut shared);
        assert_eq!(shared.activity, CaptureActivity::default());
        assert!(!shared.activity.known && !shared.activity.no_server);
    }

    fn entries(
        list: &Payload,
        read: fn(&mut Reader<'_>, u32) -> seeddesk_sound::wire::WireResult<protocol::StreamInfo>,
    ) -> Vec<protocol::StreamInfo> {
        let mut reader = Reader::over(list.bytes());
        let mut entries = Vec::new();
        while !reader.is_finished() {
            entries.push(read(&mut reader, PROTOCOL_VERSION).expect("a whole entry"));
        }
        entries
    }

    fn recording_stream(payload: &mut Payload, source: u32, corked: bool) {
        payload.u32(11);
        payload.string("Some recording");
        payload.u32(INVALID_INDEX);
        payload.u32(7);
        payload.u32(source);
        payload.sample_spec(SampleSpec {
            format: protocol::SAMPLE_FORMAT_S16LE,
            channels: 1,
            rate: 48_000,
        });
        payload.channel_map(&[0]);
        payload.usec(0);
        payload.usec(0);
        payload.string("speex-float-1");
        payload.string("protocol-native.c");
        payload.open_property_list();
        payload.property("application.name", "Somebody's recorder");
        payload.close_property_list();
        payload.boolean(corked);
        payload.cvolume(&[NORMAL_VOLUME]);
        payload.boolean(false);
        payload.boolean(true);
        payload.boolean(true);
        payload.byte(b'f');
        payload.u8(1);
        payload.open_property_list();
        payload.close_property_list();
    }

    #[test]
    fn a_long_recording_list_is_counted_per_input_and_never_refused() {
        let mut list = Payload::new();
        // A thousand streams over a hundred inputs, ten on each, named round
        // the inputs in an order that is not their numbering.
        let input = |entry: u32| 500 + (entry % 100) * 37 % 100;
        for entry in 0..1_000 {
            recording_stream(&mut list, input(entry), entry / 100 < 3);
        }
        let mut counts = CaptureCounts::default();
        for stream in entries(&list, protocol::read_recording) {
            fold_capture_stream(&mut counts, &stream);
        }
        let first: BTreeSet<u32> = (0..64).map(input).collect();
        assert_eq!(first.len(), 64);
        assert_eq!(
            counts.by_source.keys().copied().collect::<BTreeSet<_>>(),
            first
        );
        for streams in counts.by_source.values() {
            assert_eq!(
                *streams,
                SourceStreams {
                    running: 7,
                    corked: 3
                }
            );
        }
        assert_eq!(
            counts.beyond,
            SourceStreams {
                running: 36 * 7,
                corked: 36 * 3
            }
        );
        assert_eq!(counts.beyond.running + counts.beyond.corked, 360);
    }

    #[test]
    fn sixty_five_streams_on_one_microphone_are_all_counted() {
        let mut list = Payload::new();
        for _ in 0..65 {
            recording_stream(&mut list, 5, false);
        }
        let mut counts = CaptureCounts::default();
        for stream in entries(&list, protocol::read_recording) {
            fold_capture_stream(&mut counts, &stream);
        }
        let mut shared = Shared {
            capture: Some(counts),
            ..Shared::default()
        };
        shared.monitor_sources.insert(5, false);
        recount_capture_activity(&mut shared);
        assert_eq!(shared.activity.microphone_running, 65);
        assert_eq!(shared.activity.unclassified_running, 0);
    }

    /// What this connection knows about inputs follows the newest recording
    /// list, so every input it names ends up described, refused or asked
    /// about, and none is asked about twice.
    #[test]
    fn a_new_recording_list_prunes_what_is_known_about_inputs_it_no_longer_names() {
        let mut shared = Shared::default();
        for index in 1..=64 {
            shared.monitor_sources.insert(index, false);
        }
        let mut refused: BTreeSet<u32> = [2, 61].into_iter().collect();
        let mut counts = CaptureCounts::default();
        for index in 60..=70 {
            counts.add(index, false);
        }
        capture_listed(&mut shared, counts, &mut refused);
        assert_eq!(
            shared.monitor_sources.keys().copied().collect::<Vec<_>>(),
            (60..=64).collect::<Vec<_>>()
        );
        assert_eq!(refused.iter().copied().collect::<Vec<_>>(), vec![61]);

        source_described(&mut shared, 3, true);
        assert!(!shared.monitor_sources.contains_key(&3));

        let asking = BTreeSet::new();
        assert_eq!(
            unclassified_in(&shared, &asking, &refused),
            (65..=70).collect::<Vec<_>>()
        );
        for index in 65..=67 {
            source_described(&mut shared, index, false);
        }
        for index in 68..=70 {
            source_refused(&mut shared, index, &mut refused);
        }
        assert!(unclassified_in(&shared, &asking, &refused).is_empty());
        assert_eq!(shared.activity.microphone_running, 8);
        assert_eq!(shared.activity.unclassified_running, 3);

        source_refused(&mut shared, 3, &mut refused);
        assert!(!refused.contains(&3));
    }

    #[test]
    fn a_stream_list_counts_only_at_its_closing_reply_and_only_its_own_entries() {
        let (mut connection, mut server) = connected_pair();
        let older = connection
            .queue_stream_list(StreamKind::Recording)
            .expect("ask for the list");
        let newer = connection
            .queue_stream_list(StreamKind::Recording)
            .expect("ask for the list again");
        let mut capture: Option<(u32, CaptureCounts)> = Some((newer, CaptureCounts::default()));
        let mut playback: Option<(u32, usize)> = None;
        let mut older_list = Payload::new();
        recording_stream(&mut older_list, 1, false);
        recording_stream(&mut older_list, 2, false);
        let mut newer_list = Payload::new();
        recording_stream(&mut newer_list, 3, false);
        server
            .write_all(&server_packet(protocol::COMMAND_REPLY, older, &older_list))
            .unwrap();
        server
            .write_all(&server_packet(protocol::COMMAND_REPLY, newer, &newer_list))
            .unwrap();

        let shared = Mutex::new(Shared::default());
        let mut refused = BTreeSet::new();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let mut closed = Vec::new();
        while !closed.contains(&newer) {
            let packets = connection.receive().unwrap();
            fold_stream_entries(
                connection.take_stream_entries(),
                &mut playback,
                &mut capture,
            );
            with(&shared, |shared| {
                assert_eq!(shared.capture, None);
                assert_eq!(shared.activity, CaptureActivity::default());
            });
            if packets.is_empty() {
                assert!(connection.wait_ready(&bound).unwrap());
            }
            for packet in packets {
                assert_eq!(packet.command, protocol::COMMAND_REPLY);
                assert!(
                    packet.payload.is_empty(),
                    "a list closes with an empty reply"
                );
                closed.push(packet.tag);
                if let Some(counts) = closed_tally(&mut capture, packet.tag) {
                    with(&shared, |shared| {
                        capture_listed(shared, counts, &mut refused)
                    });
                }
            }
        }
        assert_eq!(closed, vec![older, newer]);
        assert!(capture.is_none() && playback.is_none());
        with(&shared, |shared| {
            assert_eq!(shared.capture, Some(counted(&[(3, 1, 0)], (0, 0))));
            assert!(shared.activity.known);
            assert_eq!(shared.activity.unclassified_running, 1);
        });
    }

    /// Only a connect that found nothing listening says there is no server;
    /// a connection that ends before it is joined leaves recording unknown.
    #[test]
    fn only_nothing_listening_reads_as_no_sound_server() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let missing = directory.path().join("native");
        assert_eq!(
            join_server(&missing).err(),
            Some(CaptureActivity::NO_SERVER)
        );

        let abandoned = directory.path().join("abandoned");
        drop(std::os::unix::net::UnixListener::bind(&abandoned).expect("bind a listener"));
        assert!(abandoned.exists(), "the socket file outlives its listener");
        assert_eq!(
            join_server(&abandoned).err(),
            Some(CaptureActivity::NO_SERVER)
        );

        let (client, server) = UnixStream::pair().expect("a socket pair");
        drop(server);
        let left = joined(Ok(client)).err();
        assert_eq!(left, Some(CaptureActivity::default()));
        assert!(!CaptureActivity::default().known && !CaptureActivity::default().no_server);

        let refused = std::io::Error::from(ErrorKind::PermissionDenied);
        assert_eq!(joined(Err(refused)).err(), Some(CaptureActivity::default()));
    }

    #[test]
    fn stand_ins_describe_a_machine_that_has_answered() {
        STAND_IN.with(|held| *held.borrow_mut() = None);
        assert_eq!(capture_activity(), CaptureActivity::NO_SERVER);

        stand_in(Some(Reading {
            percent: 50,
            muted: false,
        }));
        assert_eq!(capture_activity(), CaptureActivity::QUIET);
        stand_in(None);
        assert_eq!(capture_activity(), CaptureActivity::NO_SERVER);

        let machine = |server, checked, activity| StandInMachine {
            server,
            checked,
            activity,
            ..StandInMachine::default()
        };
        stand_in_machine(&machine(true, true, None));
        assert_eq!(capture_activity(), CaptureActivity::QUIET);
        stand_in_machine(&machine(false, true, None));
        assert_eq!(capture_activity(), CaptureActivity::NO_SERVER);
        stand_in_machine(&machine(false, false, None));
        assert_eq!(capture_activity(), CaptureActivity::default());
        stand_in_machine(&machine(false, true, Some(CaptureActivity::default())));
        assert_eq!(capture_activity(), CaptureActivity::default());

        let sources = |server_available, server_checked| CaptureSources {
            server_available,
            server_checked,
            ..CaptureSources::default()
        };
        stand_in_capture(sources(true, true));
        assert_eq!(capture_activity(), CaptureActivity::QUIET);
        stand_in_capture(sources(false, true));
        assert_eq!(capture_activity(), CaptureActivity::NO_SERVER);
        stand_in_capture(sources(false, false));
        assert_eq!(capture_activity(), CaptureActivity::default());
        STAND_IN.with(|held| *held.borrow_mut() = None);
    }

    #[test]
    fn a_command_is_framed_the_way_the_protocol_states_one() {
        let mut payload = Payload::new();
        payload.u32(protocol::COMMAND_GET_SINK_INFO);
        payload.u32(7);
        payload.u32(INVALID_INDEX);
        payload.string(protocol::DEFAULT_SINK);
        let framed = payload.framed();
        assert_eq!(
            &framed[..HEADER_BYTES],
            &[
                0x00, 0x00, 0x00, 0x1f, // the payload's own length
                0xff, 0xff, 0xff, 0xff, // the control channel
                0x00, 0x00, 0x00, 0x00, // offset, high half
                0x00, 0x00, 0x00, 0x00, // offset, low half
                0x00, 0x00, 0x00, 0x00, // flags
            ]
        );
        // Byte for byte what `pactl` sends to ask the same question.
        assert_eq!(
            &framed[HEADER_BYTES..],
            &[
                0x4c, 0x00, 0x00, 0x00, 0x15, 0x4c, 0x00, 0x00, 0x00, 0x07, 0x4c, 0xff, 0xff, 0xff,
                0xff, 0x74, b'@', b'D', b'E', b'F', b'A', b'U', b'L', b'T', b'_', b'S', b'I', b'N',
                b'K', b'@', 0x00,
            ]
        );

        let mut source = Payload::new();
        source.u32(protocol::COMMAND_GET_SOURCE_INFO);
        source.u32(8);
        source.u32(INVALID_INDEX);
        source.string(protocol::DEFAULT_SOURCE);
        let framed = source.framed();
        assert!(
            framed[HEADER_BYTES..].ends_with(b"@DEFAULT_SOURCE@\0"),
            "microphone discovery asks for the server's exact symbolic default"
        );
    }

    /// Guards against rounding drift in volume conversion (e.g. showing 34% right after setting
    /// 35%).
    #[test]
    fn every_percentage_survives_the_trip_to_the_server_and_back() {
        for percent in 0..=100 {
            assert_eq!(protocol::percent_of(protocol::volume_of(percent)), percent);
        }
        assert_eq!(protocol::volume_of(100), NORMAL_VOLUME);
        assert_eq!(protocol::volume_of(0), 0);
        // A machine set louder than normal reports what it really is rather
        // than a hundred.
        assert_eq!(protocol::percent_of(NORMAL_VOLUME * 3 / 2), 150);
    }

    #[test]
    fn a_sink_moved_to_a_new_volume_keeps_the_balance_it_was_carrying() {
        let sink = Sink {
            channels: vec![NORMAL_VOLUME, NORMAL_VOLUME / 2],
            muted: false,
            monitor: None,
            name: None,
            label: None,
        };
        let quieter = sink.at(50);
        assert_eq!(quieter.reading().percent, 50);
        assert_eq!(quieter.channels[0], NORMAL_VOLUME / 2);
        // Half of the loudest channel, before and after.
        assert_eq!(quieter.channels[1], NORMAL_VOLUME / 4);

        // A sink at silence has no balance left to keep, and levelling it is
        // what makes it recoverable at all.
        let silent = Sink {
            channels: vec![0, 0],
            muted: false,
            monitor: None,
            name: None,
            label: None,
        };
        assert_eq!(silent.at(20).channels, vec![protocol::volume_of(20); 2]);
    }

    /// A sink with no channels at all — which is not a thing a server sends,
    /// but is a thing a reader must survive — has no volume and no balance,
    /// and asking for one changes nothing rather than dividing by its peak.
    #[test]
    fn a_sink_with_no_channels_is_read_and_moved_without_falling_over() {
        let sink = Sink {
            channels: Vec::new(),
            muted: false,
            monitor: None,
            name: None,
            label: None,
        };
        assert_eq!(sink.peak(), 0);
        assert_eq!(sink.reading().percent, 0);
        assert!(sink.at(50).channels.is_empty());
    }

    #[test]
    fn audio_device_arrivals_and_removals_use_distinct_events() {
        let packet = |event| {
            let mut payload = Payload::new();
            payload.u32(event);
            payload.u32(0);
            Packet {
                command: protocol::COMMAND_SUBSCRIBE_EVENT,
                tag: u32::MAX,
                payload: payload.bytes().to_vec(),
            }
        };
        assert_eq!(
            device_sound(&packet(0x0000)),
            Some(crate::cue::Event::DeviceConnected)
        );
        assert_eq!(
            device_sound(&packet(0x0020)),
            Some(crate::cue::Event::DeviceRemoved)
        );
        for event in [0x0010, 0x0001, 0x0021, 0x0017, 0x0003] {
            assert_eq!(device_sound(&packet(event)), None);
        }
    }

    fn playback_stream(payload: &mut Payload, role: Option<&str>, muted: bool, corked: bool) {
        payload.u32(4);
        payload.string("Some stream");
        payload.u32(INVALID_INDEX);
        payload.u32(7);
        payload.u32(0);
        payload.sample_spec(SampleSpec {
            format: protocol::SAMPLE_FORMAT_S16LE,
            channels: 2,
            rate: 48_000,
        });
        payload.channel_map(&protocol::CHANNEL_POSITIONS_STEREO);
        payload.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME]);
        payload.usec(0);
        payload.usec(0);
        payload.string("speex-float-1");
        payload.string("protocol-native.c");
        payload.boolean(muted);
        payload.open_property_list();
        payload.property("application.name", "Somebody's player");
        if let Some(role) = role {
            payload.property("media.role", role);
        }
        payload.close_property_list();
        payload.boolean(corked);
        payload.boolean(true);
        payload.boolean(true);
        payload.byte(b'f');
        payload.u8(1);
        payload.open_property_list();
        payload.close_property_list();
    }

    /// Counts only running, unmuted, non-event streams as playing so the background audio bed steps
    /// aside for them.
    #[test]
    fn only_running_unmuted_non_event_streams_count_as_playing() {
        let mut payload = Payload::new();
        playback_stream(&mut payload, Some("music"), false, false);
        playback_stream(&mut payload, None, false, false);
        playback_stream(&mut payload, Some("event"), false, false);
        playback_stream(&mut payload, Some("video"), true, false);
        playback_stream(&mut payload, Some("video"), false, true);
        let playing = |list: &Payload| {
            let mut playing = 0;
            for stream in entries(list, protocol::read_playback) {
                fold_playback_stream(&mut playing, &stream);
            }
            playing
        };
        assert_eq!(playing(&payload), 2);
        assert_eq!(playing(&Payload::new()), 0);
        let mut many = Payload::new();
        for entry in 0..1_000 {
            match entry % 5 {
                0 | 1 => playback_stream(&mut many, Some("music"), false, false),
                2 => playback_stream(&mut many, Some("event"), false, false),
                3 => playback_stream(&mut many, None, true, false),
                _ => playback_stream(&mut many, None, false, true),
            }
        }
        assert_eq!(playing(&many), 400);
        let mut payload = Payload::new();
        payload.u32(0x0002);
        payload.u32(4);
        let notice = Packet {
            command: protocol::COMMAND_SUBSCRIBE_EVENT,
            tag: u32::MAX,
            payload: payload.bytes().to_vec(),
        };
        assert!(about_the_playback_streams_event(&notice));
        assert!(!about_the_sink_event(&notice) && !about_the_capture_streams_event(&notice));
        assert!(device_sound(&notice).is_none());
    }

    #[test]
    fn only_a_sink_or_the_server_changing_is_worth_asking_about() {
        let about = |event: u32| {
            let mut payload = Payload::new();
            payload.u32(event);
            payload.u32(0);
            about_the_sink_event(&Packet {
                command: protocol::COMMAND_SUBSCRIBE_EVENT,
                tag: u32::MAX,
                payload: payload.bytes().to_vec(),
            })
        };
        // A sink changed, a sink appeared, and the server's own choice of
        // default sink changed.
        assert!(about(0x0010));
        assert!(about(0x0000));
        assert!(about(0x0017));
        // A client, a module, a card, and a playing stream.
        assert!(!about(0x0015));
        assert!(!about(0x0014));
        assert!(!about(0x0019));
        assert!(!about(0x0012));
    }

    /// Where this desktop looks for the machine's sound server, which is
    /// exactly where the broker tells every application it launched to look.
    #[test]
    fn the_server_is_looked_for_in_the_sessions_own_runtime_directory() {
        assert_eq!(
            socket_path(1000),
            PathBuf::from("/run/user/1000/pulse/native")
        );
    }

    /// Isolated per-test PulseAudio server with one null sink; because it accepts anonymous
    /// loopback clients, callers must invoke `seal_test!` first to confine the port to the test's
    /// network namespace.
    struct TestServer {
        server: std::process::Child,
        socket: PathBuf,
        stderr_path: PathBuf,
        monitor: Vec<u8>,
        _directory: tempfile::TempDir,
    }

    impl TestServer {
        /// Private Unix socket avoids PipeWire 1.6/WirePlumber 0.5 TCP mutation restrictions;
        /// READY=1 waits for default-device metadata.
        fn start() -> Self {
            use std::os::fd::AsFd;
            use std::os::unix::net::UnixDatagram;

            let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
            let directory = test_server_directory();
            let runtime = directory.path().join("run");
            let home = directory.path().join("home");
            std::fs::create_dir_all(&runtime).expect("a runtime directory for the server");
            std::fs::create_dir_all(&home).expect("a home directory for the server");
            let socket = directory.path().join("native");
            let notify = directory.path().join("notify");
            let stderr_path = directory.path().join("stderr");
            let notifications =
                UnixDatagram::bind(&notify).expect("a private readiness socket for the server");
            notifications
                .set_nonblocking(true)
                .expect("a nonblocking readiness socket");
            #[allow(clippy::disallowed_methods)]
            // atomic-write: exempt the child fills this live stderr log; failure reads never treat it as a published state
            let errors =
                std::fs::File::create(&stderr_path).expect("a private sound-server diagnostic log");
            let nonce = TEST_SERVER_NONCE.fetch_add(1, Ordering::Relaxed);
            let sink_name = format!("seeddesk_test_{}_{nonce}", std::process::id());
            let server = std::process::Command::new("/usr/bin/python3")
                .args(["-c", PRIVATE_SERVER, "--supervise"])
                .args([
                    // Nothing of the machine's own configuration is loaded:
                    // this server has one null sink and one local Unix listener,
                    // and no way to reach a card.
                    "-n",
                    "--daemonize=no",
                    "--disallow-exit",
                    "--disallow-module-loading",
                    "--exit-idle-time=-1",
                    "--disable-shm=1",
                    "--log-level=error",
                    "-L",
                    &format!("module-null-sink sink_name={sink_name}"),
                ])
                .arg("-L")
                .arg(format!(
                    "module-native-protocol-unix socket={}",
                    socket.display()
                ))
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("HOME", &home)
                .env("NOTIFY_SOCKET", &notify)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(errors)
                .spawn()
                .expect("start a sound server of this test's own");
            let mut started = Self {
                server,
                socket,
                stderr_path,
                monitor: format!("{sink_name}.monitor").into_bytes(),
                _directory: directory,
            };
            let ended =
                seeddesk_wait::Process::of_child(&started.server).expect("watch the sound server");
            let mut announced = false;
            let mut last_problem = "the sound server never announced readiness".to_owned();
            while !seeddesk_test_seal::hang_guard::passed(deadline) {
                let mut message = [0_u8; 4096];
                match notifications.recv(&mut message) {
                    Ok(count) => announced |= readiness_announced(&message[..count]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => panic!("read the private sound server's readiness: {error}"),
                }
                match started.server.try_wait() {
                    Ok(Some(status)) => panic!(
                        "the test's own sound server exited with {status} during startup:\n{}",
                        started.diagnostic_tail()
                    ),
                    Ok(None) => {}
                    Err(error) => panic!("inspect the test sound server: {error}"),
                }
                if announced {
                    match open_connection(&started.socket)
                        .and_then(|mut connection| sink_from(&mut connection))
                    {
                        Ok(sink) if sink.monitor.as_deref() == Some(started.monitor.as_slice()) => {
                            return started;
                        }
                        Ok(sink) => {
                            last_problem = format!(
                                "the sound server answered with an unexpected monitor: {:?}",
                                sink.monitor
                            );
                        }
                        Err(error) => {
                            last_problem = format!("the sound server was not ready: {error:#}");
                        }
                    }
                    // Announced ready; give the listener a scheduling turn to accept.
                    std::thread::yield_now();
                } else {
                    seeddesk_wait::first_ready(
                        &[
                            (notifications.as_fd(), Interest::Readable),
                            (ended.as_fd(), Interest::Readable),
                        ],
                        &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                    )
                    .expect("wait for the test sound server's readiness");
                }
            }
            panic!(
                "the test's own sound server never answered on {} within {TEST_TIMEOUT:?}: \
                 {last_problem}\n{}",
                started.socket.display(),
                started.diagnostic_tail()
            );
        }

        fn diagnostic_tail(&self) -> String {
            use std::io::{Seek, SeekFrom};
            fn read(path: &Path) -> std::io::Result<String> {
                const LIMIT: u64 = 8 * 1024;
                let mut file = std::fs::File::open(path)?;
                let start = file.metadata()?.len().saturating_sub(LIMIT);
                file.seek(SeekFrom::Start(start))?;
                let mut bytes = Vec::new();
                file.take(LIMIT).read_to_end(&mut bytes)?;
                Ok(format!(
                    "{}{}",
                    if start > 0 {
                        "[earlier output omitted]\n"
                    } else {
                        ""
                    },
                    String::from_utf8_lossy(&bytes)
                ))
            }
            read(&self.stderr_path)
                .unwrap_or_else(|error| format!("sound-server diagnostic unavailable: {error}"))
        }

        fn join(&self) -> NonblockingConnection {
            open_connection(&self.socket).expect("join the test's own sound server")
        }

        fn join_with_version(&self, version: u32) -> NonblockingConnection {
            open_connection_version(&self.socket, version)
                .expect("join the test's own sound server")
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            if matches!(self.server.try_wait(), Ok(None)) {
                // SAFETY: this unreaped child keeps its PID until wait returns.
                let _ = unsafe { libc::kill(self.server.id() as libc::pid_t, libc::SIGTERM) };
            }
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
            if !matches!(
                seeddesk_wait::child_exit(&mut self.server, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                }),
                Ok(Some(_))
            ) {
                let _ = self.server.kill();
                let _ = self.server.wait();
            }
            if std::thread::panicking() {
                eprintln!(
                    "the owned sound-server diagnostic:\n{}",
                    self.diagnostic_tail()
                );
            }
        }
    }

    fn sink_of(server: &TestServer) -> Sink {
        let mut connection = server.join();
        sink_from(&mut connection).expect("the server describes its sink")
    }

    fn sink_from(connection: &mut NonblockingConnection) -> Result<Sink> {
        let tag = connection
            .queue(
                protocol::COMMAND_GET_SINK_INFO,
                &protocol::by_name(protocol::DEFAULT_SINK),
            )
            .context("ask the server about its sink")?;
        let answer = connection.await_answer(tag, &SOUND_SERVER.within(HANDSHAKE_TIMEOUT))?;
        read_sink(&answer.payload, connection.version()).context("the description reads as a sink")
    }

    fn until(mut answered: impl FnMut() -> bool) -> bool {
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_TIMEOUT);
        while !seeddesk_test_seal::hang_guard::passed(deadline) {
            if answered() {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    fn join_test_connection(connection: NonblockingConnection) -> std::thread::JoinHandle<()> {
        let host = HOST.get_or_init(|| Host {
            shared: Arc::new(Mutex::new(Shared::default())),
            wake: Some(Arc::new(
                Wake::new().expect("open the test sound host wakeup"),
            )),
            started: AtomicBool::new(false),
        });
        assert!(
            !host.started.swap(true, Ordering::SeqCst),
            "one test sound host is already running"
        );
        JOINED_HOST.with(|joined| joined.set(true));
        let shared = Arc::clone(&host.shared);
        let wake = Arc::clone(host.wake.as_ref().expect("the test sound host wakeup"));
        std::thread::Builder::new()
            .name("seeddesk-test-sound".to_owned())
            .spawn(move || {
                let _ = serve(connection, &shared, &wake);
            })
            .expect("start the test sound host")
    }

    /// End-to-end test against a real sound server; combines join, read, set, and external-change
    /// tracking in one test to amortize the ~1s server startup.
    #[test]
    fn a_real_sound_server_is_joined_read_set_and_followed() {
        seeddesk_test_seal::seal_test!();
        let server = TestServer::start();
        // This test is answered by the host it starts rather than by a sink
        // stood in for it, however the thread it runs on was left.
        STAND_IN.with(|held| *held.borrow_mut() = None);
        let initial = sink_of(&server);
        assert_eq!(
            initial.monitor.as_deref(),
            Some(server.monitor.as_slice()),
            "the reserved loopback port reached this test's own sound server"
        );
        assert_eq!(
            initial.reading(),
            Reading {
                percent: 100,
                muted: false
            },
            "a fresh null sink is where this test starts from"
        );

        let host = join_test_connection(server.join());
        assert!(
            until(|| reading().is_some()),
            "the desktop never read the sink of a server it had joined"
        );
        // Every other test runs beside this one, and this one is about to
        // change that sink: none of them may read it. A test on a thread of
        // its own that stood in no sink is answered with no sound server.
        assert_eq!(
            std::thread::spawn(reading)
                .join()
                .expect("read the sink from another thread"),
            None,
            "a test that joined no sound host was answered from this one"
        );
        assert_eq!(
            reading(),
            Some(Reading {
                percent: 100,
                muted: false
            })
        );
        assert!(
            until(|| {
                let sources = capture_sources();
                sources.microphone_known && sources.system_known
            }),
            "the desktop never learned both independent capture-source answers"
        );
        let sources = capture_sources();
        assert_eq!(
            sources.microphone, None,
            "a null sink's monitor may be the server default, but it is not a microphone"
        );
        assert_eq!(
            sources.system.as_deref(),
            Some(server.monitor.as_slice()),
            "system audio is the exact monitor declared by the default sink"
        );

        assert_eq!(
            ask_for(35, true),
            Some(Reading {
                percent: 35,
                muted: true
            }),
            "the answer is given to the key that asked, not to the server's reply"
        );
        assert!(
            until(|| sink_of(&server).reading()
                == Reading {
                    percent: 35,
                    muted: true
                }),
            "the server was never told, or was told something else: {:?}",
            sink_of(&server).reading()
        );
        assert!(
            until(|| reading()
                == Some(Reading {
                    percent: 35,
                    muted: true
                })),
            "the desktop never came back to what the server confirmed"
        );

        // Somebody else at the same server — a mixer, a media player, the
        // machine restoring what it had — moves the volume, and the desktop
        // hears about it without being asked.
        let mut mixer = server.join();
        let mut mixer_pending = Pending::default();
        let told = Sink {
            channels: vec![protocol::volume_of(70)],
            muted: false,
            monitor: None,
            name: None,
            label: None,
        };
        apply_sink(&mut mixer, &mut mixer_pending, &told)
            .expect("set the sink from another client");
        mixer.flush().expect("send what was set");
        assert!(
            until(|| {
                // The connection has to be read for its own answers to be
                // consumed, exactly as the desktop's host reads its own.
                let _ = mixer.receive();
                reading()
                    == Some(Reading {
                        percent: 70,
                        muted: false,
                    })
            }),
            "a change somebody else made never reached the desktop: {:?}",
            reading()
        );
        drop(mixer);
        drop(server);
        host.join().expect("reap the test sound host");
    }

    /// Plays two cues sequentially on one real-server connection to verify proper stream teardown
    /// (a leak only breaks the second cue) and continuous short-buffer feeding.
    #[test]
    fn a_continuous_stream_with_a_short_buffer_is_made_and_fed_by_a_real_server() {
        seeddesk_test_seal::seal_test!();
        let server = TestServer::start();
        let mut connection = server.join();
        let deadline = SOUND_SERVER.deadline(TEST_TIMEOUT);
        let sound = Sound {
            name: "theme-ambient",
            rate: 48_000,
            channels: 2,
            samples: Arc::from([]),
        };
        let target = 48 * 60 * 4;
        let stream = create_playback_stream(&mut connection, &sound, deadline, Some(target))
            .expect("a real server makes a short-buffered stream");
        assert!(stream.wanted > 0, "the server asks for samples at once");
        let silence = vec![0_u8; stream.wanted.min(MAX_SOUND_PACKET_BYTES)];
        connection.queue_frames(stream.channel, &silence);
        connection.flush().unwrap();
        let gone = connection
            .queue(
                protocol::COMMAND_DELETE_PLAYBACK_STREAM,
                &protocol::by_index(stream.channel),
            )
            .unwrap();
        connection
            .await_answer(gone, &SOUND_SERVER.until(deadline))
            .expect("the stream is let go of");
        sink_from(&mut connection).expect("the server still answers");
    }

    #[test]
    fn both_cues_are_played_out_by_a_real_sound_server() {
        seeddesk_test_seal::seal_test!();
        let server = TestServer::start();
        let mut connection = server.join();
        let stereo = seeddesk_ui::appearance::theme::named("paper")
            .unwrap()
            .sounds
            .window_close
            .render()
            .unwrap()
            .unwrap();
        for sound in [
            crate::cue::sound(crate::cue::Cue::Resumed),
            crate::cue::sound(crate::cue::Cue::Paused),
            Sound {
                name: "stereo-fire",
                rate: stereo.rate,
                channels: stereo.channels,
                samples: stereo.samples.into(),
            },
        ] {
            assert!(
                !sound.samples.is_empty(),
                "{} is a sound with nothing in it",
                sound.name
            );
            play_on(
                &mut connection,
                sound.clone(),
                SOUND_SERVER.deadline(TEST_TIMEOUT),
            )
            .unwrap_or_else(|error| panic!("a real server plays {}: {error:#}", sound.name));
        }
        // The connection outlived both sounds, which is what says each stream
        // was made and let go of rather than left standing.
        sink_from(&mut connection).expect("the server still answers the client that played");

        // A server too old for the request a playing client writes is told
        // nothing at all: the desktop says what it could not do rather than
        // writing a request of a shape that server never had.
        let mut ancient = server.join_with_version(PLAYBACK_MIN_VERSION - 1);
        let refusal = play_on(
            &mut ancient,
            crate::cue::sound(crate::cue::Cue::Paused),
            SOUND_SERVER.deadline(TEST_TIMEOUT),
        )
        .expect_err("a server this old is not played to");
        assert!(
            format!("{refusal:#}").contains(&format!("needs {PLAYBACK_MIN_VERSION}")),
            "the refusal says what the server would have to speak: {refusal:#}"
        );
        drop(ancient);
        drop(connection);
        drop(server);
    }

    #[test]
    fn concurrent_test_sound_servers_have_distinct_private_sockets() {
        let first = test_server_directory();
        let second = test_server_directory();
        let first_socket = first.path().join("native");
        let second_socket = second.path().join("native");
        assert_ne!(
            first_socket, second_socket,
            "simultaneous fixtures never compete for one Unix socket"
        );
        assert!(
            first_socket.as_os_str().len() > 30 && first_socket.as_os_str().len() < 100,
            "private Unix socket stays outside compact X11 lengths and within sockaddr_un"
        );
        for message in [b"READY=1".as_slice(), b"STATUS=starting\nREADY=1\n"] {
            assert!(readiness_announced(message));
        }
        for message in [
            b"".as_slice(),
            b"STATUS=listening",
            b"READY=0",
            b"READY=10",
            b"READY=1\0",
        ] {
            assert!(!readiness_announced(message));
        }
    }

    fn subscribe_event_bytes(facility: u32, event_type: u32, index: u32) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(facility | event_type);
        payload.u32(index);
        server_packet(protocol::COMMAND_SUBSCRIBE_EVENT, u32::MAX, &payload)
    }

    fn subscribe_event_packet(facility: u32, event_type: u32, index: u32) -> Packet {
        let mut payload = Payload::new();
        payload.u32(facility | event_type);
        payload.u32(index);
        Packet {
            command: protocol::COMMAND_SUBSCRIBE_EVENT,
            tag: u32::MAX,
            payload: payload.bytes().to_vec(),
        }
    }

    #[test]
    fn a_recording_reported_between_takes_is_returned_once_with_a_quiet_activity() {
        let (mut connection, mut server) = connected_pair();
        let mut shared = Shared::default();
        shared.monitor_sources.insert(3, false);
        let mut refused = BTreeSet::new();

        let busy_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        let mut busy = Payload::new();
        recording_stream(&mut busy, 3, false);
        server
            .write_all(&server_packet(protocol::COMMAND_REPLY, busy_tag, &busy))
            .unwrap();
        let mut tally = Some((busy_tag, CaptureCounts::default()));
        let mut playback = None;
        let packets = connection.receive().unwrap();
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        assert_eq!(packets.len(), 1);
        let counts = closed_tally(&mut tally, packets[0].tag).unwrap();
        capture_listed(&mut shared, counts, &mut refused);
        assert_eq!(shared.activity.microphone_running, 1);

        let quiet_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        server
            .write_all(&server_packet(
                protocol::COMMAND_REPLY,
                quiet_tag,
                &Payload::new(),
            ))
            .unwrap();
        let mut tally = Some((quiet_tag, CaptureCounts::default()));
        let packets = connection.receive().unwrap();
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        let counts = closed_tally(&mut tally, packets[0].tag).unwrap();
        capture_listed(&mut shared, counts, &mut refused);

        let first = take_capture_seen_in(&mut shared);
        assert_eq!(first.activity, CaptureActivity::QUIET);
        assert_eq!(first.evidence, Some(MicrophoneDot::Recording));

        let second = take_capture_seen_in(&mut shared);
        assert_eq!(second.activity, CaptureActivity::QUIET);
        assert_eq!(second.evidence, None);
    }

    #[test]
    fn a_source_output_event_marks_changed_until_the_next_list_closes() {
        let (mut connection, mut server) = connected_pair();
        let mut shared = Shared::default();
        let mut refused = BTreeSet::new();
        let mut playback = None;

        let first_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        let mut wire = subscribe_event_bytes(
            protocol::EVENT_FACILITY_SOURCE_OUTPUT,
            protocol::EVENT_TYPE_NEW,
            9,
        );
        wire.extend(server_packet(
            protocol::COMMAND_REPLY,
            first_tag,
            &Payload::new(),
        ));
        server.write_all(&wire).unwrap();

        let mut tally = Some((first_tag, CaptureCounts::default()));
        let packets = connection.receive().unwrap();
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        assert_eq!(packets.len(), 2);

        assert_eq!(
            packets[0].facility(),
            Some(protocol::EVENT_FACILITY_SOURCE_OUTPUT)
        );
        shared.changed_by_event = true;
        recount_capture_activity(&mut shared);
        assert!(shared.activity.changed);
        assert_eq!(shared.activity.evidence(), Some(MicrophoneDot::Unsure));

        let counts = closed_tally(&mut tally, packets[1].tag).unwrap();
        capture_listed(&mut shared, counts, &mut refused);
        assert!(!shared.activity.changed);
        let taken = take_capture_seen_in(&mut shared);
        assert_eq!(taken.activity, CaptureActivity::QUIET);
        assert_eq!(taken.evidence, Some(MicrophoneDot::Unsure));

        let second_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        let mut wire = server_packet(protocol::COMMAND_REPLY, second_tag, &Payload::new());
        wire.extend(subscribe_event_bytes(
            protocol::EVENT_FACILITY_SOURCE_OUTPUT,
            protocol::EVENT_TYPE_REMOVE,
            9,
        ));
        server.write_all(&wire).unwrap();

        let mut tally = Some((second_tag, CaptureCounts::default()));
        let packets = connection.receive().unwrap();
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        let counts = closed_tally(&mut tally, packets[0].tag).unwrap();
        capture_listed(&mut shared, counts, &mut refused);
        assert!(!shared.activity.changed);
        assert_eq!(
            packets[1].facility(),
            Some(protocol::EVENT_FACILITY_SOURCE_OUTPUT)
        );
        shared.changed_by_event = true;
        recount_capture_activity(&mut shared);
        assert!(shared.activity.changed);

        let third_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        server
            .write_all(&server_packet(
                protocol::COMMAND_REPLY,
                third_tag,
                &Payload::new(),
            ))
            .unwrap();
        let mut tally = Some((third_tag, CaptureCounts::default()));
        let packets = connection.receive().unwrap();
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        let counts = closed_tally(&mut tally, packets[0].tag).unwrap();
        capture_listed(&mut shared, counts, &mut refused);
        assert!(!shared.activity.changed);
        assert_eq!(
            take_capture_seen_in(&mut shared).evidence,
            Some(MicrophoneDot::Unsure)
        );
    }

    /// Verifies `SOURCE` change/remove keep classifications without marking `changed`, `SOURCE` new
    /// clears only its own index, and refused or stale-in-flight inputs are retried.
    #[test]
    fn source_events_keep_input_classification_and_retry_refused_sources() {
        let mut shared = Shared::default();
        let mut classifying = BTreeSet::new();
        let mut unclassifiable = BTreeSet::new();

        shared.monitor_sources.insert(1, true);
        shared.monitor_sources.insert(2, false);
        shared.capture = Some(counted(&[(1, 1, 0), (2, 1, 0)], (0, 0)));
        recount_capture_activity(&mut shared);
        let _ = take_capture_seen_in(&mut shared);

        let change_monitor = subscribe_event_packet(
            protocol::EVENT_FACILITY_SOURCE,
            protocol::EVENT_TYPE_CHANGE,
            1,
        );
        assert_eq!(change_monitor.event_index(), Some(1));
        source_event(
            &mut shared,
            &change_monitor,
            &mut classifying,
            &mut unclassifiable,
        );
        assert!(!shared.activity.changed);
        assert_eq!(shared.monitor_sources.get(&1), Some(&true));
        assert_eq!(shared.monitor_sources.get(&2), Some(&false));

        let remove_monitor = subscribe_event_packet(
            protocol::EVENT_FACILITY_SOURCE,
            protocol::EVENT_TYPE_REMOVE,
            1,
        );
        source_event(
            &mut shared,
            &remove_monitor,
            &mut classifying,
            &mut unclassifiable,
        );
        assert_eq!(shared.monitor_sources.get(&1), Some(&true));
        assert_eq!(shared.monitor_sources.get(&2), Some(&false));

        let new_monitor =
            subscribe_event_packet(protocol::EVENT_FACILITY_SOURCE, protocol::EVENT_TYPE_NEW, 1);
        source_event(
            &mut shared,
            &new_monitor,
            &mut classifying,
            &mut unclassifiable,
        );
        assert!(!shared.monitor_sources.contains_key(&1));
        assert_eq!(shared.monitor_sources.get(&2), Some(&false));
        assert_eq!(shared.activity.unclassified_running, 1);
        assert_eq!(shared.activity.microphone_running, 1);

        let mut shared = Shared::default();
        let mut classifying = BTreeSet::new();
        let mut unclassifiable = BTreeSet::new();
        capture_listed(
            &mut shared,
            counted(&[(7, 1, 0)], (0, 0)),
            &mut unclassifiable,
        );
        assert_eq!(
            unclassified_in(&shared, &classifying, &unclassifiable),
            vec![7]
        );
        classifying.insert(7);
        assert!(classifying.remove(&7));
        source_refused(&mut shared, 7, &mut unclassifiable);
        assert!(unclassified_in(&shared, &classifying, &unclassifiable).is_empty());
        assert_eq!(shared.activity.unclassified_running, 1);

        let change_refused = subscribe_event_packet(
            protocol::EVENT_FACILITY_SOURCE,
            protocol::EVENT_TYPE_CHANGE,
            7,
        );
        source_event(
            &mut shared,
            &change_refused,
            &mut classifying,
            &mut unclassifiable,
        );
        assert_eq!(
            unclassified_in(&shared, &classifying, &unclassifiable),
            vec![7]
        );
        source_described(&mut shared, 7, false);
        assert_eq!(shared.activity.microphone_running, 1);
        assert_eq!(shared.activity.unclassified_running, 0);
        assert_eq!(
            take_capture_seen_in(&mut shared).evidence,
            Some(MicrophoneDot::Recording)
        );

        // Input changed between question and refusal: `classifying.remove` is
        // false, so the stale refusal is not recorded and it is asked again.
        let mut shared = Shared::default();
        let mut classifying = BTreeSet::new();
        let mut unclassifiable = BTreeSet::new();
        capture_listed(
            &mut shared,
            counted(&[(8, 1, 0)], (0, 0)),
            &mut unclassifiable,
        );
        classifying.insert(8);
        let change_in_flight = subscribe_event_packet(
            protocol::EVENT_FACILITY_SOURCE,
            protocol::EVENT_TYPE_CHANGE,
            8,
        );
        source_event(
            &mut shared,
            &change_in_flight,
            &mut classifying,
            &mut unclassifiable,
        );
        if classifying.remove(&8) {
            source_refused(&mut shared, 8, &mut unclassifiable);
        }
        assert!(
            !unclassifiable.contains(&8),
            "a stale refusal after a source change must not freeze the input as unclassifiable"
        );
        assert_eq!(
            unclassified_in(&shared, &classifying, &unclassifiable),
            vec![8]
        );
    }

    #[test]
    fn a_list_padded_past_receive_bytes_marks_changed_while_being_read() {
        let (mut connection, mut server) = connected_pair();
        let mut shared = Shared::default();
        let mut refused = BTreeSet::new();
        let mut playback = None;

        let tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        let mut list = Payload::new();
        while list.bytes().len() <= RECEIVE_BYTES + 4096 {
            recording_stream(&mut list, 4, true);
        }
        let framed = server_packet(protocol::COMMAND_REPLY, tag, &list);
        assert!(framed.len() > RECEIVE_BYTES + 4096);

        let mut tally = Some((tag, CaptureCounts::default()));
        // Write only the first RECEIVE_BYTES + 1024 bytes so receive #1 hits
        // RECEIVE_BYTES and leaves the list open.
        let split = RECEIVE_BYTES + 1024;
        server.write_all(&framed[..split]).unwrap();
        let packets = connection.receive().unwrap();
        let behind = connection.server_may_be_waiting();
        assert!(behind);
        if shared.behind != behind {
            shared.behind = behind;
            recount_capture_activity(&mut shared);
        }
        fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
        assert!(packets.is_empty());
        assert!(shared.activity.changed);
        assert_eq!(shared.activity.evidence(), Some(MicrophoneDot::Unsure));

        server.write_all(&framed[split..]).unwrap();
        let mut closed = false;
        while !closed {
            let packets = connection.receive().unwrap();
            let behind = connection.server_may_be_waiting();
            if shared.behind != behind {
                shared.behind = behind;
                recount_capture_activity(&mut shared);
            }
            fold_stream_entries(connection.take_stream_entries(), &mut playback, &mut tally);
            for packet in packets {
                if let Some(counts) = closed_tally(&mut tally, packet.tag) {
                    capture_listed(&mut shared, counts, &mut refused);
                    closed = true;
                }
            }
        }
        if shared.behind {
            let _ = connection.receive().unwrap();
            shared.behind = connection.server_may_be_waiting();
            recount_capture_activity(&mut shared);
        }
        assert!(!shared.activity.changed);
        let taken = take_capture_seen_in(&mut shared);
        assert!(!taken.activity.changed);
        assert_eq!(taken.evidence, Some(MicrophoneDot::Unsure));
    }

    #[test]
    fn starting_without_a_recording_produces_no_evidence_and_no_ring() {
        let mut shared = Shared::default();
        assert!(!publish(&mut shared, CaptureActivity::NO_SERVER));
        assert!(!publish(&mut shared, CaptureActivity::NO_SERVER));
        let taken = take_capture_seen_in(&mut shared);
        assert_eq!(taken.activity, CaptureActivity::NO_SERVER);
        assert_eq!(taken.evidence, None);
        assert_eq!(taken.activity.dot(), None);

        let mut shared = Shared::default();
        assert!(!publish(&mut shared, CaptureActivity::default()));
        assert!(!publish(&mut shared, CaptureActivity::QUIET));
        let taken = take_capture_seen_in(&mut shared);
        assert_eq!(taken.activity, CaptureActivity::QUIET);
        assert_eq!(taken.evidence, None);
        assert_eq!(taken.activity.dot(), None);
    }

    /// Evidence published before a connection ends is still returned even when
    /// the current activity says `NO_SERVER`, and `publish` rings at most once
    /// per rise of evidence (at most twice between takes, never for unknown).
    #[test]
    fn evidence_published_before_disconnect_survives_no_server_and_rings_at_most_twice() {
        let mut shared = Shared::default();
        let unsure = CaptureActivity {
            known: true,
            changed: true,
            ..CaptureActivity::default()
        };
        let recording = CaptureActivity {
            known: true,
            microphone_running: 1,
            ..CaptureActivity::default()
        };

        assert!(!publish(&mut shared, CaptureActivity::default()));
        assert_eq!(shared.activity.dot(), Some(MicrophoneDot::Unsure));
        assert_eq!(shared.activity.evidence(), None);

        assert!(publish(&mut shared, unsure));
        assert!(!publish(&mut shared, unsure));
        assert!(!publish(&mut shared, CaptureActivity::QUIET));

        assert!(publish(&mut shared, recording));
        assert!(!publish(&mut shared, recording));
        shared.changed_by_event = false;
        shared.behind = false;
        assert!(!publish(&mut shared, CaptureActivity::NO_SERVER));

        let first = take_capture_seen_in(&mut shared);
        assert_eq!(first.activity, CaptureActivity::NO_SERVER);
        assert_eq!(first.evidence, Some(MicrophoneDot::Recording));

        let second = take_capture_seen_in(&mut shared);
        assert_eq!(second.evidence, None);
        assert!(publish(&mut shared, recording));
    }

    fn read_client_command(server: &mut UnixStream) -> (u32, u32) {
        let mut header = [0u8; HEADER_BYTES];
        server.read_exact(&mut header).unwrap();
        let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let mut body = vec![0u8; length];
        server.read_exact(&mut body).unwrap();
        let mut reader = Reader::over(&body);
        let command = reader.u32().unwrap();
        let tag = reader.u32().unwrap();
        (command, tag)
    }

    fn server_info_payload(package: &str) -> Payload {
        let mut payload = Payload::new();
        payload.string(package);
        payload.string("1.0.5");
        payload.string("user");
        payload.string("host");
        payload.sample_spec(seeddesk_sound::wire::SampleSpec {
            format: 3,
            channels: 2,
            rate: 48_000,
        });
        payload.string("sink.default");
        payload.string("source.default");
        payload
    }

    fn run_server_info_round(shared: &Arc<Mutex<Shared>>, reply: Option<&str>) -> Vec<u32> {
        let (connection, mut server) = connected_pair();
        let wake = Wake::new().unwrap();
        let loop_shared = Arc::clone(shared);
        let handle = std::thread::spawn(move || {
            let _ = serve(connection, &loop_shared, &wake);
        });

        let mut seen_commands = Vec::new();
        let mut server_info_tag = None;
        let mut sink_tag = None;
        let mut streams_tag = None;
        let mut playback_tag = None;
        while server_info_tag.is_none()
            || sink_tag.is_none()
            || streams_tag.is_none()
            || playback_tag.is_none()
        {
            let (command, tag) = read_client_command(&mut server);
            seen_commands.push(command);
            match command {
                protocol::COMMAND_GET_SERVER_INFO => server_info_tag = Some(tag),
                protocol::COMMAND_GET_SINK_INFO => sink_tag = Some(tag),
                protocol::COMMAND_GET_SOURCE_OUTPUT_INFO_LIST => streams_tag = Some(tag),
                protocol::COMMAND_GET_SINK_INPUT_INFO_LIST => playback_tag = Some(tag),
                _ => {}
            }
        }
        // Answers in request order (ServerInfo, SinkInfo, Streams): guards against a `ServerInfo`
        // error falling into the catch-all `COMMAND_ERROR` arm, setting `sink.refresh = true`, and
        // immediately re-queueing `COMMAND_GET_SINK_INFO`.
        let mut err_payload = Payload::new();
        err_payload.u32(1);
        let mut wire = match reply {
            Some(package) => server_packet(
                protocol::COMMAND_REPLY,
                server_info_tag.unwrap(),
                &server_info_payload(package),
            ),
            None => server_packet(
                protocol::COMMAND_ERROR,
                server_info_tag.unwrap(),
                &err_payload,
            ),
        };
        wire.extend(server_packet(
            protocol::COMMAND_ERROR,
            sink_tag.unwrap(),
            &err_payload,
        ));
        wire.extend(server_packet(
            protocol::COMMAND_REPLY,
            streams_tag.unwrap(),
            &Payload::new(),
        ));
        server.write_all(&wire).unwrap();

        assert!(until(|| with(shared, |shared| shared.activity.known)));
        server.set_nonblocking(true).unwrap();
        let mut extra = [0u8; 64];
        let extra_read = server.read(&mut extra);
        assert!(
            matches!(extra_read, Err(ref e) if e.kind() == ErrorKind::WouldBlock),
            "unexpected extra command after server info reply: {extra_read:?}"
        );
        drop(server);
        handle.join().unwrap();
        seen_commands
    }

    #[test]
    fn server_info_tracks_pipewire_across_reconnects_refusals_and_no_server() {
        seeddesk_test_seal::seal_test!();
        STAND_IN.with(|held| *held.borrow_mut() = None);
        assert!(!sound_server_on_pipewire());

        let shared = Arc::new(Mutex::new(Shared::default()));

        let commands = run_server_info_round(&shared, Some("PulseAudio (on PipeWire 1.0.5)"));
        assert!(commands.contains(&protocol::COMMAND_GET_SERVER_INFO));
        assert!(with(&shared, |shared| shared.on_pipewire));

        // Ending a connection keeps `on_pipewire` across a restart.
        with(&shared, |shared| {
            server_left(shared, CaptureActivity::default());
        });
        assert!(with(&shared, |shared| shared.on_pipewire));

        run_server_info_round(&shared, Some("pulseaudio"));
        assert!(!with(&shared, |shared| shared.on_pipewire));

        // A refusal on `COMMAND_GET_SERVER_INFO` clears `on_pipewire` without
        // re-asking about the sink.
        run_server_info_round(&shared, Some("PulseAudio (on PipeWire 1.0.5)"));
        assert!(with(&shared, |shared| shared.on_pipewire));
        run_server_info_round(&shared, None);
        assert!(!with(&shared, |shared| shared.on_pipewire));

        run_server_info_round(&shared, Some("PulseAudio (on PipeWire 1.0.5)"));
        assert!(with(&shared, |shared| shared.on_pipewire));
        with(&shared, |shared| {
            server_left(shared, CaptureActivity::NO_SERVER);
        });
        assert!(!with(&shared, |shared| shared.on_pipewire));

        stand_in_on_pipewire(true);
        assert!(sound_server_on_pipewire());
        stand_in_on_pipewire(false);
        assert!(!sound_server_on_pipewire());
        STAND_IN.with(|held| *held.borrow_mut() = None);
    }

    #[test]
    fn a_device_name_that_is_not_text_is_shortened_and_the_rest_is_read() {
        fn device_payload(
            name: &str,
            description: &[u8],
            volume: u32,
            muted: bool,
            monitor_index: u32,
            monitor_name: Option<&str>,
        ) -> Vec<u8> {
            let mut payload = Payload::new();
            payload.u32(11);
            payload.string(name);
            payload.string_bytes(description);
            payload.sample_spec(SampleSpec {
                format: protocol::SAMPLE_FORMAT_S16LE,
                channels: 2,
                rate: 48_000,
            });
            payload.channel_map(&[1, 2]);
            payload.u32(2);
            payload.cvolume(&[volume, volume]);
            payload.boolean(muted);
            payload.u32(monitor_index);
            match monitor_name {
                Some(monitor) => payload.string(monitor),
                None => payload.no_string(),
            }
            payload.bytes().to_vec()
        }

        let cyrillic = "ж".repeat(150);
        let cases: &[(&[u8], bool, &str)] = &[
            (&[0xff, 0xfe], true, "invalid UTF-8 bytes"),
            (cyrillic.as_bytes(), true, "150 Cyrillic letters"),
            (b"", false, "empty name"),
        ];

        for &(description, expect_some, case_name) in cases {
            let sink_bytes = device_payload(
                "test-sink",
                description,
                NORMAL_VOLUME / 2,
                true,
                3,
                Some("test-sink.monitor"),
            );
            let sink = read_sink(&sink_bytes, PROTOCOL_VERSION)
                .unwrap_or_else(|error| panic!("sink {case_name} failed to parse: {error:#}"));
            assert_eq!(sink.reading().percent, 50, "sink volume for {case_name}");
            assert!(sink.muted, "sink mute for {case_name}");
            assert_eq!(sink.name.as_deref(), Some(b"test-sink".as_slice()));
            assert_eq!(
                sink.label.is_some(),
                expect_some,
                "sink label for {case_name}"
            );
            if let Some(label) = &sink.label {
                assert!(
                    !label.is_empty() && label.len() <= MAX_DEVICE_LABEL_BYTES,
                    "sink label length for {case_name}: {}",
                    label.len()
                );
            }

            let source_bytes = device_payload(
                "test-source",
                description,
                NORMAL_VOLUME,
                true,
                INVALID_INDEX,
                None,
            );
            let source = read_source(&source_bytes, PROTOCOL_VERSION)
                .unwrap_or_else(|error| panic!("source {case_name} failed to parse: {error:#}"));
            assert_eq!(source.name, b"test-source");
            assert!(source.muted, "source mute for {case_name}");
            assert!(!source.monitor);
            assert_eq!(
                source.label.is_some(),
                expect_some,
                "source label for {case_name}"
            );
            if let Some(label) = &source.label {
                assert!(
                    !label.is_empty() && label.len() <= MAX_DEVICE_LABEL_BYTES,
                    "source label length for {case_name}: {}",
                    label.len()
                );
            }
        }
    }

    #[test]
    fn sound_slot_limit_admits_concurrent_strums_and_caps_runaway_servers() {
        let in_flight = AtomicUsize::new(0);
        let mut claimed = 0;
        while try_claim_sound_slot(&in_flight) {
            claimed += 1;
        }
        assert_eq!(claimed, MAX_SOUNDS_IN_FLIGHT);
        assert!(claimed >= 14);
        assert!(!try_claim_sound_slot(&in_flight));
        in_flight.fetch_sub(1, Ordering::SeqCst);
        assert!(try_claim_sound_slot(&in_flight));
    }
}

#[cfg(feature = "test-support")]
thread_local! {
    static TEST_PLAYBACK_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "test-support")]
pub fn record_playback_for_test() {
    TEST_PLAYBACK_ACTIVE.with(|active| active.set(true));
}
