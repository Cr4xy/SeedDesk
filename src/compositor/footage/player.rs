//! Plays a demo script frame by frame on the session's manual clock.
//!
//! Script time and the clock are one: frame `n` is composed when the clock
//! has moved `n` refresh periods past the first frame, and the hand acts at
//! the exact script instants between frames, so its key presses, clicks and
//! glides carry the timestamps a person's would. Nothing here reads real
//! time; a recording depends only on the script and the build.

use super::audio::Soundtrack;
use super::background::{BackgroundHalves, Half};
use super::clock::{self, FootageClock};
use super::encoder::{Encoder, VIDEO_FILE};
use super::internet;
use super::keyboard::{self, Stroke};
use super::machine::{self, Machine};
use super::script::{self, Action, App, Button, Ease, KeyChord, Script, Target, BROWSER};
use super::sidecar::{self, Sidecar};
use super::theme_artwork;
use crate::compositor::headless::actual_clients::{ClientProgram, OwnedClient};
use crate::compositor::headless::launches::{HeadlessLaunch, StandIn};
use crate::compositor::headless::software_rendering::SoftwareFrame;
use crate::compositor::headless::{centre, HeadlessSession, HeadlessStart, VirtualDisplay};
use crate::compositor::headless::{MIDDLE_BUTTON, PRIMARY_BUTTON, SECONDARY_BUTTON};
use crate::model::{Point, Rect};
use crate::window_access::{
    WindowGeometry, WindowInput, WindowOperation, WindowSessionCommand, WindowSessionReply,
};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

pub(super) const OUTPUT: &str = "Virtual-1";
/// The application id of the Mutator, which the recorder starts as the
/// Mutator's test executable playing its footage role.
const MUTATOR: &str = "mutator";
/// That role: the real Mutator window over the recorder's display and clock
/// (`crates/seeddesk-mutator/src/frontend/headless/footage.rs`).
const MUTATOR_ROLE: &str = "frontend::headless::footage::recorded_window";
/// The session account's name, which the Start menu shows, in place of the
/// recording machine's.
pub(super) const ACCOUNT: &str = "seeddesk";
pub(super) const SCRIPT_FILE: &str = "script.footage";
pub(in crate::compositor) const REPOSITORY_APPS_FILE: &str = "repository-apps.json";
const MARKS_DIRECTORY: &str = "marks";
/// Written by Mutator's footage role in the session directory as a JSON list of script names for
/// loaded previews, before answering the press timestamp so later launches see it.
const PREVIEWS_FILE: &str = "footage-previews.json";
const FAILED_PICTURE: &str = "failed";

const CLICK_HOLD: Duration = Duration::from_millis(70);
const DOUBLE_CLICK_GAP: Duration = Duration::from_millis(90);
const KEY_TIME: Duration = Duration::from_millis(160);

pub(in crate::compositor) struct Recording {
    /// SHA-256 of every frame's pixels, in order.
    pub(in crate::compositor) frames: Vec<String>,
    pub(in crate::compositor) sidecar: serde_json::Value,
    /// Every marked frame's RGBA pixels, by its mark, rows of the video's
    /// width.
    pub(in crate::compositor) marked: Vec<(String, Vec<u8>)>,
}

impl Recording {
    pub(in crate::compositor) fn write_marked(&self, directory: &Path) -> Result<()> {
        std::fs::create_dir_all(directory)?;
        let size = |field: &str| {
            self.sidecar["video"][field]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .context("the sidecar names the video's size")
        };
        let (width, height) = (size("width")?, size("height")?);
        for (name, pixels) in &self.marked {
            seeddesk_atomic_file::write(
                directory.join(format!("{name}.png")),
                crate::png::encode_rgba(width, height, pixels)?,
            )?;
        }
        Ok(())
    }
}

pub(in crate::compositor) fn keep_marked_as_evidence(directory: &Path, takes: &[&str]) {
    seeddesk_test_seal::evidence::on_failure(|sink| {
        for take in takes {
            let Ok(pictures) = std::fs::read_dir(directory.join(format!("{take}.marks"))) else {
                continue;
            };
            for picture in pictures.flatten() {
                let name = picture.file_name().to_string_lossy().into_owned();
                let _ = sink.keep_file(
                    &format!("{take}-{name}"),
                    &picture.path(),
                    8 * 1024 * 1024,
                    seeddesk_test_seal::evidence::End::Head,
                );
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum Typing {
    /// As a keyboard sends them, one after another, with no new time told
    /// between them, then answered once the character is typed: what the
    /// recorder does.
    AsTyped,
    /// Each told the time again and answered before the next is sent, as
    /// the machine's timing could also have an application read them. A
    /// recording must not depend on which: a test plays both.
    EachAnswered,
    /// Pauses apps except while the recorder waits on them, simulating worst-case slow apps; guards
    /// against clock-dependent bugs like an app reading a release late and requesting minimise on
    /// the next tick.
    ToStoppedApplications,
}

pub(in crate::compositor) fn record(
    script: &Script,
    script_text: &str,
    output: Option<&Path>,
) -> Result<Recording> {
    record_typing(script, script_text, output, Typing::AsTyped)
}

pub(in crate::compositor) fn record_typing(
    script: &Script,
    script_text: &str,
    output: Option<&Path>,
    typing: Typing,
) -> Result<Recording> {
    record_with(
        script,
        script_text,
        output,
        typing,
        RepositoryApps::default(),
    )
}

pub(in crate::compositor) fn record_with(
    script: &Script,
    script_text: &str,
    output: Option<&Path>,
    typing: Typing,
    repository_apps: RepositoryApps,
) -> Result<Recording> {
    play(
        Player::start(script, script_text, output, true, repository_apps)?,
        typing,
    )
}

/// Tests [`record`] when a footage app exits with a failure reason before the next clock tick (e.g.
/// Mutator's footage role after confirming Restart SeedDesk) so nothing stalls waiting for the
/// clock.
#[cfg(test)]
pub(in crate::compositor) fn record_after_a_footage_failure(
    script: &Script,
    script_text: &str,
    reason: &str,
) -> Result<Recording> {
    let player = Player::start(script, script_text, None, true, RepositoryApps::default())?;
    seeddesk_atomic_file::write(&player.failure, reason.as_bytes())?;
    play(player, Typing::AsTyped)
}

#[cfg(test)]
pub(in crate::compositor) fn record_with_aids(
    script: &Script,
    script_text: &str,
    aids: &[seeddesk_ui::accessibility::service::Change],
) -> Result<Recording> {
    use seeddesk_ui::accessibility::service::Request;
    let mut player = Player::start(script, script_text, None, true, RepositoryApps::default())?;
    for aid in aids {
        let request = serde_json::to_vec(&Request::new(Some(*aid)))?;
        let call = player
            .session
            .call_desktop_service_as_application(APPEARANCE_CALLER, &request);
        let answer: serde_json::Value = serde_json::from_slice(&player.session.answer(&call))?;
        ensure!(
            answer.get("aids").is_some(),
            "the desktop did not take {aid:?}: {answer}"
        );
    }
    player.fence()?;
    play(player, Typing::AsTyped)
}

#[cfg(test)]
pub(super) fn at_marks<T>(
    script: &Script,
    script_text: &str,
    mut observe: impl FnMut(&mut HeadlessSession) -> Result<T>,
) -> Result<Vec<(String, T)>> {
    let mut player = Player::start(script, script_text, None, true, RepositoryApps::default())?;
    let mut read = Vec::new();
    for action in &script.actions {
        player.line = action.line;
        player
            .act(&action.item)
            .with_context(|| format!("script line {}", action.line))?;
        if let Action::Mark(name) = &action.item {
            player.run_until(player.at)?;
            read.push((name.clone(), observe(&mut player.session)?));
        }
    }
    player.finish()?;
    Ok(read)
}

/// [`record`] without the video: the sound, the sidecar and the marked pictures,
/// for a test on a machine without the video encoder.
pub(in crate::compositor) fn record_without_video(
    script: &Script,
    script_text: &str,
    output: &Path,
) -> Result<Recording> {
    play(
        Player::start(
            script,
            script_text,
            Some(output),
            false,
            RepositoryApps::default(),
        )?,
        Typing::AsTyped,
    )
}

fn play(mut player: Player<'_>, typing: Typing) -> Result<Recording> {
    let script = player.script;
    player.typing = typing;
    for action in &script.actions {
        player.line = action.line;
        // A footage application that stopped and said why fails the line it
        // stopped in, even when nothing the line did waited for it.
        if let Err(error) = player
            .act(&action.item)
            .and_then(|()| player.failed_footage())
            .with_context(|| format!("script line {}", action.line))
        {
            return Err(match player.keep_failure() {
                Ok(()) => error,
                Err(keeping) => error.context(format!(
                    "and the recording up to the failure could not be kept: {keeping:#}"
                )),
            });
        }
    }
    player.finish()
}

/// Plays a script ending in `open` with [`HeadlessSession::hold_launch_answers`] (no frames kept or
/// apps started) to test worst-case late launch worker timing.
pub(in crate::compositor) fn play_with_late_launch_answers(
    script: &Script,
    script_text: &str,
) -> Result<()> {
    let mut player = Player::start(script, script_text, None, true, RepositoryApps::default())?;
    player.session.hold_launch_answers();
    for action in &script.actions {
        player.line = action.line;
        player
            .act(&action.item)
            .with_context(|| format!("script line {}", action.line))?;
    }
    Ok(())
}

struct Player<'a> {
    session: HeadlessSession,
    background: BackgroundHalves,
    /// The machine's network and Bluetooth, when the script gives it any.
    /// It outlives the session, as a machine's services outlive its desktop.
    machine: Option<Machine>,
    /// The clock's reading once the bar had last read the machine's radios.
    radios_read: Duration,
    script: &'a Script,
    output: Option<&'a Path>,
    encoder: Option<Encoder>,
    sidecar: Sidecar,
    refresh_mhz: u64,
    /// The clock's reading at the first recorded frame.
    origin: Duration,
    /// The next frame to compose.
    frame: u64,
    /// Where the script stands: when its next line acts.
    at: Duration,
    pointer: Point,
    held: Vec<u32>,
    typing: Typing,
    stopped: bool,
    random: u64,
    footage: FootageClock,
    clients: Vec<OwnedClient>,
    launches_seen: usize,
    /// An application just started: present its window, unkept, until it
    /// stops changing, before the next frame is kept.
    started: bool,
    mutator_started: bool,
    last_layout: Option<(LayoutKey, usize)>,
    /// Marked frames still to compose, each with its mark.
    pictures: Vec<(u64, String)>,
    output_rectangle: Rect,
    scale: f64,
    digests: Vec<String>,
    marked: Vec<(String, Vec<u8>)>,
    /// The script line acting, for the progress a recording reports and for
    /// the Mutator to name when the line fails there.
    line: usize,
    /// Where a footage application that cannot go on writes why before it
    /// ends: the Mutator, when the script asks what its window cannot do.
    failure: std::path::PathBuf,
    repository_apps: RepositoryApps,
    /// The wall clock's reading at the first recorded frame, which the
    /// sounds the generation plays are dated by.
    origin_wall: std::time::SystemTime,
    /// The windows shared through Take Over, the newest last: its agent is
    /// the one the `agent-` lines drive.
    controls: Vec<Control>,
    /// Programs off the recorder's clock (the browser), and the launches
    /// that started them, whose windows the recorder never waits for.
    externals: Vec<OwnedClient>,
    external_launches: Vec<u64>,
    /// Since when, in real time and in script time, frames are paced to real
    /// time ([`Self::pace`]): from the first program off the clock on.
    paced_from: Option<(std::time::Instant, Duration)>,
    bridge: Option<seeddesk_core::egress_proxy::LoopbackBridge>,
}

/// A window a chat controls through Take Over, as the recording drives it.
struct Control {
    chat: String,
    session: String,
    window: u64,
    /// Where the agent's pointer is on the desktop, once it has moved.
    agent: Option<Point>,
}

fn control_session(chat: &str) -> String {
    hex(&Sha256::digest(format!("footage take-over {chat}").as_bytes())[..16])
}

/// The agent's pointer's buttons, as evdev numbers them.
const AGENT_PRIMARY: u32 = 0x110;

/// A recording says how far it got after this many kept frames
/// (`scripts/footage.py` adds the rate it measures).
const PROGRESS_FRAMES: u64 = 100;

/// Timeout (15 min) for footage apps to answer a tick; far longer than the harness guard because
/// heavy software-rendered work (e.g. Calculator 3D shapes) takes tens of seconds per frame, while
/// still catching hangs.
const ANSWER_GUARD: Duration = Duration::from_secs(15 * 60);

/// What a layout depends on: the desktop's state and scene, and every
/// window's committed content.
type LayoutKey = (u64, u64, Vec<(u64, Option<String>)>, Option<Rect>);

impl<'a> Player<'a> {
    fn start(
        script: &'a Script,
        script_text: &str,
        output: Option<&'a Path>,
        video: bool,
        repository_apps: RepositoryApps,
    ) -> Result<Self> {
        let display = script.display;
        let mut start = HeadlessStart::new(&[VirtualDisplay::with_modes(
            OUTPUT,
            &[(display.width, display.height, display.refresh_hz)],
        )])
        .host_keyboard(&script.keyboard.layout, &script.keyboard.variant, "")
        // What the generation plays, for the sidecar and the sound file; no
        // device sounds it.
        .record_sounds()
        // Programs show the home's path; a random directory name would
        // differ between recordings.
        .directory_name("seeddesk")
        // The Start menu names the session's account; the recording
        // machine's own must never show.
        .account_name(ACCOUNT)
        .home_file(
            ".config/seeddesk/appearance/preferences.json",
            appearance(&script.appearance)?,
        );
        if let Some(clock) = script.clock {
            // Before the session's first reading of the time, so the bar,
            // the home folder and every program read the script's date.
            start = start.wall_start(clock);
        }
        if display.scale_percent != 100 || script.bar.is_some() {
            // The bar's edge is the desktop's own stored choice, which
            // Settings' display page makes, by the display's name.
            let generation = match &script.bar {
                Some(edge) => serde_json::json!({
                    "hidden_bars": [],
                    "bar_edges": { OUTPUT: edge },
                }),
                None => serde_json::Value::Null,
            };
            start = start.store(serde_json::to_vec(&serde_json::json!({
                "schema": 2,
                "displays": [{
                    "name": OUTPUT, "enabled": true, "x": 0, "y": 0,
                    "mode": {
                        "width": display.width,
                        "height": display.height,
                        "refresh_mhz": u32::from(display.refresh_hz) * 1000,
                    },
                    "scale_percent": display.scale_percent,
                    "primary": true,
                }],
                "generation": generation,
            }))?);
        }
        for (path, contents) in &script.files {
            start = start.home_file(path, contents.as_bytes().to_vec());
        }
        let catalog = catalog()?;
        let mut halves = Vec::new();
        for app in &script.apps {
            if app.external() {
                start = start.application(StandIn::catalogued(browser_entry(
                    &catalog,
                    &repository_apps,
                )?));
                continue;
            }
            if app.id == MUTATOR {
                // The Mutator is the generation's own, not a catalogued app.
                start = start.application(StandIn::generation(MUTATOR));
                continue;
            }
            let offered = match &app.repository {
                None => &catalog,
                Some(_) => &repository_apps.applications,
            };
            let application = offered
                .iter()
                .find(|application| {
                    application.id == app.id && application.repository == app.repository
                })
                .with_context(|| match &app.repository {
                    None => format!("the built app catalog has no {}", app.id),
                    Some(repository) => format!(
                        "no footage build of {} from the asset repository {repository} was made; \
                         `make footage` makes it",
                        app.id
                    ),
                })?;
            // The session starts no background half: the recorder starts a
            // repository app's. A built-in's (Settings') stays a stand-in's.
            if app.repository.is_some() && application.background {
                halves.push(Half::of(
                    &app.id,
                    &application.capabilities.app_ipc,
                    &repository_apps.executables,
                )?);
            }
            let mut application = application.clone();
            if app.id == script::SEEDTERM && app.repository.is_none() {
                // Disable XWayland for built-in SeedTerm: its sealed shell starts no real programs,
                // so no X server is needed.
                application.xwayland = false;
            }
            start = start.application(StandIn::catalogued(application));
        }
        // The machine's radios answer before the generation first looks.
        let machine = script
            .radios
            .any()
            .then(|| Machine::start(&script.radios))
            .transpose()?;
        let mut session = HeadlessSession::start_with(start);
        if let Some(path) = &script.checkout {
            copy_checkout(
                Path::new(env!("CARGO_MANIFEST_DIR")),
                &session.directory().join("home").join(path),
            )?;
        }
        let background = BackgroundHalves::start(&halves, &session.directory().join("home"))?;
        // The bar shows the time from the first frame on, then ticks each
        // wall second as a live session's does.
        session.next_wall_tick = Some(crate::clock::wall());
        session.tick_wall_clock();
        session.enable_software_rendering();
        if script.pointer_hidden {
            session.show_pointer_in_frames(false);
        }
        // The bar reads the machine's radios and sound status on threads of
        // their own, in real time; the clock stands still until initial
        // checks finish and any scripted radio labels appear.
        await_status_checked(&mut session);
        await_labels(
            &mut session,
            "the bar to read the recorded machine's radios",
            &script.radios.labels(),
        );
        let footage = FootageClock::offer(&session.runtime.wayland.display_handle, session.clock());
        let layout = session.layout();
        let output_rectangle = layout[0];
        if script.theme_artwork {
            let daemon = theme_artwork::start(&display, output_rectangle)?;
            session
                .runtime
                .software_rendering
                .as_mut()
                .expect("enabled above")
                .background_daemon = Some(daemon);
        }
        let scale = f64::from(display.scale_percent) / 100.0;
        let refresh_mhz = u64::try_from(session.displays()[0].mode.refresh_mhz)?;
        // The hand rests a little right of and below the middle of the
        // screen, where a person's pointer usually is.
        let pointer = Point {
            x: f64::from(output_rectangle.x) + f64::from(output_rectangle.width) * 0.62,
            y: f64::from(output_rectangle.y) + f64::from(output_rectangle.height) * 0.6,
        };
        // The hand's mouse is reported as a live session reports one, so
        // what needs a hand's motion before it acts — dwell clicking — acts
        // on the hand's.
        session.observe_the_pointer();
        session.move_pointer(pointer);
        let (width, height) = (u32::from(display.width), u32::from(display.height));
        let encoder = output
            .filter(|_| video)
            .map(|directory| Encoder::start(directory, width, height, u32::try_from(refresh_mhz)?))
            .transpose()?;
        let mut sidecar = Sidecar::new(
            sidecar::Video {
                file: VIDEO_FILE,
                codec: "ffv1",
                width,
                height,
                rate: sidecar::Rate {
                    numerator: u32::try_from(refresh_mhz)?,
                    denominator: 1000,
                },
                frames: 0,
            },
            sidecar::Display {
                logical_width: f64::from(output_rectangle.width),
                logical_height: f64::from(output_rectangle.height),
                scale,
            },
            sidecar::ScriptRecord {
                file: SCRIPT_FILE,
                sha256: hex(&Sha256::digest(script_text.as_bytes())),
            },
        );
        sidecar.pointer_hidden = script.pointer_hidden;
        sidecar.theme_artwork = script.theme_artwork.then_some("full");
        // A repository app's background half runs on the machine's clock.
        sidecar.exact = script.exact() && halves.is_empty();
        sidecar.network = script.internet.then_some("internet");
        let mut player = Self {
            background,
            origin: session.clock().elapsed(),
            radios_read: session.clock().elapsed(),
            session,
            machine,
            script,
            output,
            encoder,
            sidecar,
            refresh_mhz,
            frame: 0,
            at: Duration::ZERO,
            pointer,
            held: Vec::new(),
            typing: Typing::AsTyped,
            stopped: false,
            random: script.seed ^ 0x9E37_79B9_7F4A_7C15,
            footage,
            clients: Vec::new(),
            launches_seen: 0,
            started: false,
            mutator_started: false,
            last_layout: None,
            pictures: Vec::new(),
            output_rectangle,
            scale,
            digests: Vec::new(),
            marked: Vec::new(),
            line: 0,
            failure: std::path::PathBuf::new(),
            repository_apps,
            origin_wall: std::time::UNIX_EPOCH,
            controls: Vec::new(),
            externals: Vec::new(),
            external_launches: Vec::new(),
            paced_from: None,
            bridge: if script.internet {
                Some(internet::bridge()?.context(
                    "the script asks for the internet, but no server outside the seal was named \
                     to the recording",
                )?)
            } else {
                None
            },
        };
        player.failure = player.session.directory().join("footage-failure.txt");
        // The desktop comes up and settles on the clock, presenting every
        // frame as a display would, before anything is kept.
        let lead_in_frames = player.frames_within(script.lead_in);
        for _ in 0..lead_in_frames {
            let next = player.frame_time(1);
            player.advance_to(next)?;
            player.session.prepare_background();
            player.session.render_output(OUTPUT);
            player.fence()?;
            player.origin = player.session.clock().elapsed();
        }
        player.await_background(None);
        player.origin_wall = crate::clock::wall();
        stamp_home(
            &player.session.directory().join("home"),
            crate::clock::wall(),
        )?;
        Ok(player)
    }

    fn finish(mut self) -> Result<Recording> {
        self.run_until(self.at)?;
        // A mark at the very end names a frame still to come.
        while self.frame == 0 || !self.pictures.is_empty() {
            let time = self.frame_time(self.frame);
            self.advance_to(time)?;
            self.capture()?;
        }
        ensure!(
            self.held.is_empty(),
            "the script ends with a button still held"
        );
        let sidecar = self.close()?;
        Ok(Recording {
            frames: self.digests,
            sidecar,
            marked: self.marked,
        })
    }

    fn close(&mut self) -> Result<serde_json::Value> {
        self.wake_applications()?;
        self.sidecar.video.frames = self.frame;
        let soundtrack = self.soundtrack()?;
        self.sidecar.sounds = soundtrack.named();
        self.sidecar.audio = Some(soundtrack.write(self.output, self.frame, self.refresh_mhz)?);
        let sidecar = serde_json::to_value(&self.sidecar)?;
        if let Some(encoder) = self.encoder.take() {
            encoder.finish()?;
        }
        // Every program the script started ends, and its whole tree is
        // reaped, before the session and its home go.
        for mut client in self.clients.drain(..).chain(self.externals.drain(..)) {
            client.process.cancel()?;
            client.process.finish()?;
        }
        self.background.end()?;
        if let Some(directory) = self.output {
            seeddesk_atomic_file::write(
                directory.join(sidecar::SIDECAR_FILE),
                serde_json::to_vec_pretty(&sidecar)?,
            )?;
        }
        Ok(sidecar)
    }

    fn soundtrack(&self) -> Result<Soundtrack> {
        let path = self.session.sounds_played();
        let journal = match std::fs::read_to_string(&path) {
            Ok(journal) => journal,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("read the sounds {}", path.display()))
            }
        };
        let origin = self
            .origin_wall
            .duration_since(std::time::UNIX_EPOCH)
            .context("the session's time is after the epoch")?;
        Soundtrack::read(&journal, origin)
    }

    /// On failure, saves the current screen as `marks/failed.png` and closes the video, sound and
    /// sidecar (marked `incomplete`) up to the last kept frame.
    fn keep_failure(&mut self) -> Result<()> {
        if self.output.is_none() {
            return Ok(());
        }
        self.session.prepare_background();
        let frame = self.session.render_output(OUTPUT);
        self.keep_picture(FAILED_PICTURE, &frame)?;
        self.sidecar.incomplete = true;
        self.close().map(|_| ())
    }

    fn frame_time(&self, frame: u64) -> Duration {
        let nanos = u128::from(frame) * 1_000_000_000_000 / u128::from(self.refresh_mhz);
        Duration::from_nanos(u64::try_from(nanos).expect("a recording shorter than centuries"))
    }

    fn frames_within(&self, span: Duration) -> u64 {
        let frames = span.as_nanos() * u128::from(self.refresh_mhz) / 1_000_000_000_000;
        u64::try_from(frames).expect("a lead-in of reasonable length")
    }

    /// Advances the clock to `at` and fences until all apps have drawn, preventing machine-timing
    /// races where input events (e.g. Shift + letter) interleave across a tick.
    fn advance_to(&mut self, at: Duration) -> Result<()> {
        let now = self.session.clock().elapsed() - self.origin;
        if at > now {
            self.session.advance(at - now);
            self.fence()?;
        }
        Ok(())
    }

    /// Attaches new launches and loops (up to 32 rounds) with the clock paused until apps and
    /// desktop stop exchanging state/content changes (e.g. minimise requests), isolating recording
    /// from app speed.
    fn fence(&mut self) -> Result<()> {
        self.wake_applications()?;
        self.attach_launches()?;
        if self.footage.waiting().0 == 0 {
            // An application that stopped after saying why waits for nothing
            // any more, and what it said still fails the line: its process
            // may end before or after the clock is next told.
            return self.failed_footage();
        }
        let mut last = None;
        for _ in 0..32 {
            let before = self.shown();
            self.footage.tell_the_time();
            self.await_footage(
                "the footage applications to draw what the time asked",
                |footage| footage.settled(),
            )?;
            self.attach_launches()?;
            let after = self.shown();
            if after == before {
                return self.stop_applications();
            }
            last = Some((before, after));
        }
        bail!(
            "an application kept drawing while the clock stood still{}",
            last.map_or(String::new(), |(before, after)| self
                .what_changed(&before, &after))
        )
    }

    fn what_changed(&self, before: &LayoutKey, after: &LayoutKey) -> String {
        let mut changed = Vec::new();
        if before.0 != after.0 {
            changed.push("the desktop's state".to_owned());
        }
        if before.1 != after.1 {
            changed.push("the desktop's scene".to_owned());
        }
        for (window, commit) in &after.2 {
            if !before.2.contains(&(*window, commit.clone())) {
                let title = self
                    .session
                    .runtime
                    .wayland
                    .windows
                    .iter()
                    .find(|known| known.id == *window)
                    .map_or(String::new(), |known| known.shell.title().to_string());
                changed.push(format!("the window {title:?}"));
            }
        }
        if before.3 != after.3 {
            changed.push("the text caret".to_owned());
        }
        format!(": {} changed in its last round", changed.join(", "))
    }

    fn stop_applications(&mut self) -> Result<()> {
        if self.typing == Typing::ToStoppedApplications {
            for client in &mut self.clients {
                client.process.pause()?;
            }
            self.stopped = true;
        }
        Ok(())
    }

    fn wake_applications(&mut self) -> Result<()> {
        if std::mem::take(&mut self.stopped) {
            for client in &mut self.clients {
                client.process.resume()?;
            }
        }
        Ok(())
    }

    fn inventory(&mut self) -> Result<crate::widget_inspection::UiInventory> {
        let stopped = self.stopped;
        self.wake_applications()?;
        let inventory = self.session.ui_inventory();
        if stopped {
            self.stop_applications()?;
        }
        Ok(inventory)
    }

    /// Waits until `done` holds for the footage applications, or one of them
    /// has said why it cannot go on, which fails the line being played.
    fn await_footage(&mut self, what: &str, done: impl Fn(&FootageClock) -> bool) -> Result<()> {
        let footage = self.footage.clone();
        let failure = self.failure.clone();
        self.session
            .wait_for_within(what, ANSWER_GUARD, |_| done(&footage) || failure.exists());
        self.failed_footage()
    }

    fn previews(&self) -> Result<Vec<String>> {
        let path = self
            .failure
            .parent()
            .context("the recording's directory")?
            .join(PREVIEWS_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("read the loaded previews {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => {
                Err(error).with_context(|| format!("read the loaded previews {}", path.display()))
            }
        }
    }

    fn failed_footage(&self) -> Result<()> {
        match std::fs::read_to_string(&self.failure) {
            Ok(reason) => bail!("{}", reason.trim_end()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("read why a footage application stopped"),
        }
    }

    /// Presents unkept frames with the clock paused until newly started windows finish drawing from
    /// their startup events, preventing real-time event arrival races from leaking into kept
    /// frames.
    fn settle_started_windows(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.started) {
            return Ok(());
        }
        for _ in 0..8 {
            let before = self.commits();
            self.session.render_output(OUTPUT);
            self.fence()?;
            if self.commits() == before {
                return Ok(());
            }
        }
        bail!("a newly started application kept drawing while the clock stood still")
    }

    fn shown(&self) -> LayoutKey {
        // A program off the clock changes the desktop's state whenever it
        // likes (its title as a page loads): then only the windows on the
        // clock say whether a round changed what is shown.
        let off_clock = !self.external_launches.is_empty();
        (
            if off_clock {
                0
            } else {
                self.session.runtime.wayland.state_revision
            },
            if off_clock {
                0
            } else {
                self.session.runtime.wayland.desktop_scene_revision
            },
            self.commits(),
            self.caret(),
        )
    }

    fn caret(&self) -> Option<Rect> {
        match self.session.runtime.wayland.target_geometry_now().caret {
            crate::desktop_protocol::TargetGeometry::Rectangle { rectangle } => Some(rectangle),
            _ => None,
        }
    }

    fn commits(&self) -> Vec<(u64, Option<String>)> {
        self.session
            .runtime
            .wayland
            .windows
            .iter()
            // A program off the clock draws whenever it likes: no round of
            // answers waits for it, and its drawing settles nothing.
            .filter(|window| !self.off_clock(window.application_instance.as_ref()))
            .map(|window| {
                (
                    window.id,
                    self.session
                        .window_buffer_commit(window.id)
                        .map(|commit| format!("{commit:?}")),
                )
            })
            .collect()
    }

    fn attach_launches(&mut self) -> Result<()> {
        while self.launches_seen < self.session.launches().len() {
            let launch = self.session.launches()[self.launches_seen].clone();
            self.launches_seen += 1;
            let HeadlessLaunch::Started(launch) = launch else {
                bail!("the desktop refused a launch: {launch:?}");
            };
            let app = self
                .script
                .apps
                .iter()
                .find(|app| app.id == launch.application_id)
                .with_context(|| {
                    format!(
                        "the desktop launched {}, which the script does not declare with `app`",
                        launch.application_id
                    )
                })?;
            if app.external() {
                self.attach_external(&launch)?;
                continue;
            }
            let mut program = footage_program(
                app,
                self.script,
                &self.failure,
                &self.repository_apps,
                &self.previews()?,
            )?
            .env(
                "SEEDDESK_FOOTAGE_TIME",
                clock::starting_time(self.session.clock()),
            );
            for argument in &launch.arguments {
                program = program.arg(argument.clone());
            }
            let bound = self.footage.waiting().0;
            let mut client = self.session.launch_client(&launch, program)?;
            client.release()?;
            let footage = self.footage.clone();
            let failure = self.failure.clone();
            self.session.wait_for(
                "the footage application to take the recorder's clock",
                |_| footage.waiting().0 > bound || failure.exists(),
            );
            self.failed_footage()?;
            // It draws only when told the time, and every time it is told,
            // the compositor has taken in all it did before: first its
            // window, made before it reads anything.
            let serial = launch.serial;
            self.session
                .wait_for("the footage application's window to be made", |session| {
                    session.runtime.wayland.windows.iter().any(|window| {
                        window.application_instance
                            == Some(
                                crate::desktop_protocol::DesktopApplicationInstance::Launch {
                                    serial,
                                },
                            )
                    })
                });
            let mut rounds = 0;
            while client.windows(&self.session).is_empty() {
                rounds += 1;
                ensure!(
                    rounds <= 1000,
                    "{} took the clock but never showed a window",
                    launch.application_id
                );
                ensure!(
                    !client.process.snapshot()?.complete,
                    "{} ended before showing a window",
                    launch.application_id
                );
                self.footage.tell_the_time();
                self.await_footage(
                    "the footage application to draw what the time asked",
                    |footage| footage.settled(),
                )?;
            }
            self.clients.push(client);
            self.started = true;
            self.mutator_started |= launch.application_id == MUTATOR;
        }
        Ok(())
    }

    /// Composes and keeps every frame due up to and including script time
    /// `until`, then stands the clock at `until`: a frame shows everything
    /// the script did before its instant.
    fn run_until(&mut self, until: Duration) -> Result<()> {
        self.run_frames_until(until, |_, _| Ok(()))
    }

    /// As [`Self::run_until`], letting `before` act at each frame's instant
    /// before it is composed: the hand moving along a glide.
    fn run_frames_until(
        &mut self,
        until: Duration,
        mut before: impl FnMut(&mut Self, Duration) -> Result<()>,
    ) -> Result<()> {
        while self.frame_time(self.frame) <= until {
            let time = self.frame_time(self.frame);
            self.advance_to(time)?;
            before(self, time)?;
            self.capture()?;
        }
        self.advance_to(until)
    }

    fn capture(&mut self) -> Result<()> {
        self.pace();
        self.fence()?;
        self.settle_started_windows()?;
        self.session.prepare_background();
        let layout = self.layout()?;
        let frame = self.session.render_output(OUTPUT);
        // What the presented frame lets the applications draw next reaches
        // the broker before the hand acts again.
        self.fence()?;
        ensure!(
            frame.identity.width == u32::from(self.script.display.width)
                && frame.identity.height == u32::from(self.script.display.height),
            "the display was composed at {}x{}, not the script's size",
            frame.identity.width,
            frame.identity.height
        );
        let digest = hex(&Sha256::digest(&frame.pixels));
        if let Some(encoder) = &mut self.encoder {
            encoder.write(&frame.pixels)?;
        }
        let marked = self
            .pictures
            .iter()
            .filter(|(index, _)| *index == self.frame)
            .map(|(_, name)| name.clone())
            .collect::<Vec<_>>();
        self.pictures.retain(|(index, _)| *index != self.frame);
        for name in marked {
            self.keep_picture(&name, &frame)?;
            self.marked.push((name, frame.pixels.to_vec()));
        }
        let pointer = self.to_video_point(frame.identity.rendered_pointer);
        self.sidecar.frames.push(sidecar::Frame {
            time: self.frame_time(self.frame).as_secs_f64(),
            pointer,
            layout,
            sha256: digest.clone(),
        });
        self.digests.push(digest);
        self.frame += 1;
        if self.output.is_some() && self.frame.is_multiple_of(PROGRESS_FRAMES) {
            let last = self.script.actions.last().map_or(0, |action| action.line);
            println!(
                "footage: frame {} kept, at script line {} of {last}",
                self.frame, self.line
            );
        }
        Ok(())
    }

    fn keep_picture(&self, name: &str, frame: &SoftwareFrame) -> Result<()> {
        let Some(directory) = self.output else {
            return Ok(());
        };
        let marks = directory.join(MARKS_DIRECTORY);
        std::fs::create_dir_all(&marks)?;
        let png =
            crate::png::encode_rgba(frame.identity.width, frame.identity.height, &frame.pixels)?;
        seeddesk_atomic_file::write(marks.join(format!("{name}.png")), png)?;
        Ok(())
    }

    fn frame_at_or_after(&self, at: Duration) -> u64 {
        let frames = (at.as_nanos() * u128::from(self.refresh_mhz)).div_ceil(1_000_000_000_000);
        u64::try_from(frames).expect("a recording shorter than centuries")
    }

    fn layout(&mut self) -> Result<usize> {
        let key = self.shown();
        if let Some((last, index)) = &self.last_layout {
            if *last == key {
                return Ok(*index);
            }
        }
        let inventory = self.inventory()?;
        let wayland = &self.session.runtime.wayland;
        let windows = wayland
            .windows
            .iter()
            .filter(|window| window.mapped && window.presentation.shown && window.shell.alive())
            .map(|window| sidecar::Window {
                id: window.id,
                app: window.application.clone(),
                title: window.shell.title().to_string(),
                rect: self.to_video(window.rectangle),
                content: self.to_video(window.client_rectangle()),
                focused: wayland.focused_window == Some(window.id),
                maximized: window.presentation.maximized,
            })
            .collect();
        let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        let mut controls = Vec::new();
        for source in &inventory.sources {
            let name = if source.window.is_none() {
                "desktop".to_owned()
            } else {
                source.application_id.clone()
            };
            for node in &source.nodes {
                let spans = node.region.spans.iter().filter(|span| span.coverage > 0);
                let mut bounds: Option<[f64; 4]> = None;
                for span in spans {
                    let r = span.rectangle;
                    let (left, top) = (f64::from(r.x) / unit, f64::from(r.y) / unit);
                    let (right, bottom) = (
                        f64::from(r.x + r.width) / unit,
                        f64::from(r.y + r.height) / unit,
                    );
                    bounds = Some(match bounds {
                        None => [left, top, right, bottom],
                        Some([l, t, rr, b]) => {
                            [l.min(left), t.min(top), rr.max(right), b.max(bottom)]
                        }
                    });
                }
                let Some([left, top, right, bottom]) = bounds else {
                    continue;
                };
                let origin = self.to_video_point(Point { x: left, y: top });
                controls.push(sidecar::Control {
                    source: name.clone(),
                    window: source.window,
                    role: node.role.clone(),
                    label: node.label.clone(),
                    id: node.control_id.clone(),
                    enabled: node.interaction.enabled,
                    rect: [
                        origin[0],
                        origin[1],
                        (right - left) * self.scale,
                        (bottom - top) * self.scale,
                    ],
                });
            }
        }
        let caret = key.3.map(|rectangle| self.to_video(rectangle));
        let index = self.sidecar.layout(sidecar::Layout {
            windows,
            controls,
            caret,
        });
        self.last_layout = Some((key, index));
        Ok(index)
    }

    fn to_video_point(&self, point: Point) -> [f64; 2] {
        [
            (point.x - f64::from(self.output_rectangle.x)) * self.scale,
            (point.y - f64::from(self.output_rectangle.y)) * self.scale,
        ]
    }

    fn to_video(&self, rectangle: Rect) -> sidecar::Box4 {
        let [x, y] = self.to_video_point(Point {
            x: f64::from(rectangle.x),
            y: f64::from(rectangle.y),
        });
        [
            x,
            y,
            f64::from(rectangle.width) * self.scale,
            f64::from(rectangle.height) * self.scale,
        ]
    }

    fn act(&mut self, action: &Action) -> Result<()> {
        if !matches!(action, Action::Mark(_)) {
            self.run_until(self.at)?;
        }
        match action {
            Action::Wait(time) => self.at += *time,
            Action::Mark(name) => {
                ensure!(
                    !self.sidecar.marks.iter().any(|mark| mark.name == *name),
                    "the mark {name} is set twice"
                );
                // The next frame still to compose, at or after the mark's
                // instant; the script goes on from that frame's instant, so
                // the frame shows exactly what the script did before the mark.
                let frame = self.frame_at_or_after(self.at).max(self.frame);
                self.at = self.frame_time(frame);
                self.sidecar.marks.push(sidecar::Mark {
                    name: name.clone(),
                    frame,
                    time: self.at.as_secs_f64(),
                    picture: format!("{MARKS_DIRECTORY}/{name}.png"),
                });
                self.pictures.push((frame, name.clone()));
                return Ok(());
            }
            Action::Key(chord) => {
                self.press_chord(chord)?;
                self.at += KEY_TIME;
            }
            Action::HoldKey { chord, held } => self.hold_chord(chord, *held)?,
            Action::Type { text, cadence } => self.type_text(text, *cadence)?,
            Action::Open { label } => self.open(label)?,
            Action::WaitFor { target, within } => {
                self.wait_for(target, *within)?;
            }
            Action::Glide { target, over, ease } => {
                let to = self.target(target)?;
                self.glide(to, *over, *ease)?;
            }
            Action::Jump(target) => {
                let to = self.target(target)?;
                self.move_to(to);
                self.taken_in()?;
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                if let Some(target) = target {
                    let to = self.target(target)?;
                    self.glide(to, None, Ease::IN_OUT)?;
                    self.at += Duration::from_millis(60);
                    self.run_until(self.at)?;
                }
                for press in 0..*count {
                    if press > 0 {
                        self.at += DOUBLE_CLICK_GAP;
                        self.run_until(self.at)?;
                    }
                    self.button(*button, true)?;
                    self.at += CLICK_HOLD;
                    self.run_until(self.at)?;
                    self.button(*button, false)?;
                }
                self.at += Duration::from_millis(120);
            }
            Action::Drag { target, over, ease } => {
                self.button(Button::Primary, true)?;
                self.at += Duration::from_millis(90);
                self.run_until(self.at)?;
                let to = self.target(target)?;
                self.glide(to, *over, *ease)?;
                self.at += Duration::from_millis(70);
                self.run_until(self.at)?;
                self.button(Button::Primary, false)?;
                self.at += Duration::from_millis(120);
            }
            Action::Scroll { notches, over } => {
                let count = notches.unsigned_abs();
                let start = self.at;
                for notch in 0..count {
                    self.at = start + *over * notch / count;
                    self.run_until(self.at)?;
                    self.session.pointer_wheel(notches.signum());
                    self.taken_in()?;
                }
                self.at = start + *over;
            }
            Action::Press(button) => self.button(*button, true)?,
            Action::Release(button) => self.button(*button, false)?,
            Action::Ask { chat, text } => {
                self.cue(&serde_json::json!({"chat": chat, "ask": text}))?;
            }
            Action::Progress { chat, text, update } => {
                self.cue(&serde_json::json!({"chat": chat, "progress": text, "update": update}))?;
            }
            Action::Offer { chat, offer } => {
                let mut cue = serde_json::json!({"chat": chat, "offer": offer.word()});
                if let script::Offer::Untested(Some(path)) = offer {
                    cue["path"] = serde_json::json!(path);
                }
                self.cue(&cue)?;
            }
            Action::Gate { chat, gate } => {
                let mut cue = serde_json::json!({"chat": chat, "gate": gate.word()});
                if let script::Gate::Running(Some(jobs)) = gate {
                    cue["jobs"] = serde_json::json!([jobs.passed, jobs.total, jobs.running]);
                }
                self.cue(&cue)?;
            }
            Action::Queued { chat } => {
                self.cue(&serde_json::json!({"chat": chat, "queued": true}))?;
            }
            Action::Landed { chat, restart } => {
                self.cue(&serde_json::json!({"chat": chat, "landed": true, "restart": restart}))?;
            }
            Action::FinishReview { chat } => {
                self.cue(&serde_json::json!({"chat": chat, "finish_review": true}))?;
            }
            Action::Appearance(choices) => self.change_appearance(choices)?,
            Action::Bluetooth(on) => self.switch_bluetooth(*on)?,
            Action::TakeOver { chat, window, tint } => self.take_over(chat, window, *tint)?,
            Action::AgentGlide { target, over } => {
                let to = self.target(target)?;
                self.agent_glide(to, *over)?;
            }
            Action::AgentClick { target } => {
                if let Some(target) = target {
                    let to = self.target(target)?;
                    self.agent_glide(to, None)?;
                    self.at += Duration::from_millis(60);
                    self.run_until(self.at)?;
                }
                self.agent_click()?;
            }
            Action::AgentKey(chord) => self.agent_key(chord)?,
            Action::AgentType { text, cadence } => self.agent_type(text, *cadence)?,
            Action::AgentScroll { notches, over } => self.agent_scroll(*notches, *over)?,
            Action::TakeBack { target } => self.take_back(target.as_ref())?,
            Action::HoldFor { title, within } => self.hold_for(title, *within)?,
            Action::Resume { chat } => {
                let session = self
                    .controls
                    .iter()
                    .rev()
                    .find(|control| control.chat == *chat)
                    .map(|control| control.session.clone())
                    .with_context(|| format!("no window is shared with the chat {chat:?}"))?;
                self.window_request(&session, WindowSessionCommand::Resume)?;
                self.show_control(chat, &session)?;
                self.at += Duration::from_millis(120);
            }
            Action::Reply {
                chat,
                text,
                cadence,
                model,
            } => {
                for word in text.split_inclusive(char::is_whitespace) {
                    self.run_until(self.at)?;
                    self.cue(&serde_json::json!({"chat": chat, "delta": word, "model": model}))?;
                    let share = 0.6 + 0.8 * self.random();
                    self.at += cadence.mul_f64(share);
                }
                self.run_until(self.at)?;
                self.cue(&serde_json::json!({"chat": chat, "done": true, "model": model}))?;
            }
        }
        Ok(())
    }

    /// Starts the browser for `launch`: off the recorder's clock, so it
    /// takes no time from it and the recorder waits, in real time, only
    /// for its first window.
    fn attach_external(
        &mut self,
        launch: &crate::compositor::headless::launches::StartedLaunch,
    ) -> Result<()> {
        let build = self
            .repository_apps
            .browser
            .clone()
            .context("no browser was fetched; `make footage` fetches it for `app browser`")?;
        let profile = self.session.directory().join("browser-profile");
        std::fs::create_dir_all(profile.join("Default"))?;
        // Set Chromium's "Use system title bar and borders" (`custom_chrome_frame: false`) so the
        // desktop draws the title bar; a browser-drawn frame would hide Take Over's frame and
        // badge.
        seeddesk_atomic_file::write(
            profile.join("Default/Preferences"),
            serde_json::to_vec(&serde_json::json!({
                "browser": {"custom_chrome_frame": false},
            }))?,
        )?;
        let mut program = ClientProgram::executable(build.executable)
            .arg("--ozone-platform=wayland")
            .arg("--disable-gpu")
            // Chrome for Testing leaves out the bar above every page that
            // calls it a build for tests only in the mode its own graphics
            // tests run in; it draws without a graphics card here anyway.
            .arg("--test-type=gpu")
            .arg("--autoplay-policy=no-user-gesture-required")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-default-apps")
            .arg("--password-store=basic")
            .arg("--mute-audio")
            .arg("--lang=en-US")
            .arg(format!("--user-data-dir={}", profile.display()));
        program = match &self.bridge {
            Some(bridge) => program.arg(format!("--proxy-server={}", bridge.proxy_url())),
            // Without the internet the browser reaches nothing, and says so
            // at once instead of waiting for a lookup.
            None => program.arg("--proxy-server=http://127.0.0.1:9"),
        };
        for argument in &launch.arguments {
            program = program.arg(argument.clone());
        }
        let mut client = self.session.launch_client(launch, program)?;
        client.release()?;
        let serial = launch.serial;
        self.external_launches.push(serial);
        self.session
            .wait_for("the browser's first window", |session| {
                session.runtime.wayland.windows.iter().any(|window| {
                    window.mapped
                        && window.application_instance
                            == Some(
                                crate::desktop_protocol::DesktopApplicationInstance::Launch {
                                    serial,
                                },
                            )
                })
            });
        self.externals.push(client);
        if self.paced_from.is_none() {
            self.paced_from = Some((real_now(), self.frame_time(self.frame)));
        }
        Ok(())
    }

    /// Keeps frames, never ahead of real time, until the title of a window
    /// of a program off the clock holds `title`: a page the browser loads
    /// arrives when the internet sends it, and the film shows it loading.
    fn hold_for(&mut self, title: &str, within: Duration) -> Result<()> {
        ensure!(
            !self.external_launches.is_empty(),
            "no program off the recorder's clock runs yet: open the browser first"
        );
        let start = self.at;
        loop {
            if self.external_title_holds(title) {
                return Ok(());
            }
            if self.at - start >= within {
                let shown = self
                    .session
                    .runtime
                    .wayland
                    .windows
                    .iter()
                    .filter(|window| self.off_clock(window.application_instance.as_ref()))
                    .map(|window| format!("{:?}", window.shell.title()))
                    .collect::<Vec<_>>();
                bail!(
                    "no browser window's title held {title:?} within {within:?}; the browser shows {}",
                    if shown.is_empty() {
                        "no window".to_owned()
                    } else {
                        shown.join(", ")
                    }
                );
            }
            self.at = self.frame_time(self.frame).max(self.at);
            self.run_until(self.at)?;
        }
    }

    fn off_clock(
        &self,
        instance: Option<&crate::desktop_protocol::DesktopApplicationInstance>,
    ) -> bool {
        matches!(
            instance,
            Some(crate::desktop_protocol::DesktopApplicationInstance::Launch { serial })
                if self.external_launches.contains(serial)
        )
    }

    fn external_title_holds(&self, title: &str) -> bool {
        self.session.runtime.wayland.windows.iter().any(|window| {
            window.mapped
                && window.shell.alive()
                && self.off_clock(window.application_instance.as_ref())
                && window.shell.title().contains(title)
        })
    }

    /// Paces frame composition to real time once an off-clock program (browser) is running,
    /// preventing the fast synthetic clock from outrunning page loads and video playback.
    fn pace(&mut self) {
        let Some((wall, script)) = self.paced_from else {
            return;
        };
        let due = wall + self.frame_time(self.frame).saturating_sub(script);
        self.session.wait_for(
            "real time to reach the next frame of a program off the clock",
            |_| real_now() >= due,
        );
    }

    /// Asks the broker's window-control sessions, as the Mutator and the
    /// chat's host would, and waits until every application took in what
    /// it delivered.
    fn window_request(
        &mut self,
        session: &str,
        command: WindowSessionCommand,
    ) -> Result<WindowSessionReply> {
        let reply = self
            .session
            .runtime
            .window_session_request(session, command)?;
        if let Some(error) = &reply.error {
            bail!("Take Over refused: {error}");
        }
        self.taken_in()?;
        Ok(reply)
    }

    /// Shows the chat's Take Over session in the Mutator, as its host
    /// reports it there, when the Mutator runs and has the chat.
    fn show_control(&mut self, chat: &str, session: &str) -> Result<()> {
        let known = super::script::titled(self.script, chat);
        if !self.mutator_started || !known {
            return Ok(());
        }
        let status = self
            .window_request(session, WindowSessionCommand::Inspect)?
            .state;
        self.cue(&serde_json::json!({"chat": chat, "window_control": status}))
    }

    fn control(&self) -> Result<&Control> {
        self.controls
            .last()
            .context("no window is shared with an agent: `take-over` one first")
    }

    fn take_over(&mut self, chat: &str, window: &Target, tint: u8) -> Result<()> {
        let session = control_session(chat);
        let to = self.target(window)?;
        let reply = self.window_request(&session, WindowSessionCommand::Pick)?;
        ensure!(
            reply.state.phase == "picking",
            "Take Over did not open its picker: it is {}",
            reply.state.phase
        );
        self.glide(to, None, Ease::IN_OUT)?;
        self.at += Duration::from_millis(60);
        self.run_until(self.at)?;
        self.button(Button::Primary, true)?;
        self.at += CLICK_HOLD;
        self.run_until(self.at)?;
        self.button(Button::Primary, false)?;
        let state = self
            .window_request(&session, WindowSessionCommand::Inspect)?
            .state;
        let picked = state
            .pending
            .as_ref()
            .map(|info| info.window)
            .with_context(|| {
                format!(
                    "the hand's click picked no window: Take Over is {}",
                    state.phase
                )
            })?;
        // The person reads the confirmation and allows control.
        self.at += Duration::from_millis(500);
        self.run_until(self.at)?;
        self.window_request(
            &session,
            WindowSessionCommand::Confirm {
                window: picked,
                label: chat.to_owned(),
                tint,
            },
        )?;
        self.show_control(chat, &session)?;
        self.controls.push(Control {
            chat: chat.to_owned(),
            session,
            window: picked,
            agent: None,
        });
        self.at += Duration::from_millis(120);
        Ok(())
    }

    /// The controlled window's capture geometry and where its content is on
    /// the desktop, which the agent's coordinates are counted in.
    fn controlled(&mut self) -> Result<(String, u64, WindowGeometry, Rect)> {
        let (session, window) = {
            let control = self.control()?;
            (control.session.clone(), control.window)
        };
        let state = self
            .window_request(
                &session,
                WindowSessionCommand::Operate {
                    request: WindowOperation::Status,
                },
            )?
            .state;
        let geometry = state
            .windows
            .iter()
            .find(|info| info.window == window)
            .map(|info| info.geometry)
            .context("the shared window has closed")?;
        let client = self
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .context("the shared window has closed")?
            .client_rectangle();
        Ok((session, window, geometry, client))
    }

    fn agent_input(
        &mut self,
        session: &str,
        window: u64,
        geometry: WindowGeometry,
        events: Vec<WindowInput>,
    ) -> Result<()> {
        self.window_request(
            session,
            WindowSessionCommand::Operate {
                request: WindowOperation::Input {
                    window,
                    geometry,
                    events,
                },
            },
        )?;
        Ok(())
    }

    /// The agent's pointer to `point` on the desktop, which must lie on the
    /// window it controls.
    fn agent_motion(
        &mut self,
        session: &str,
        window: u64,
        geometry: WindowGeometry,
        client: Rect,
        point: Point,
    ) -> Result<()> {
        let scale = f64::from(geometry.scale_percent.max(1)) / 100.0;
        let x = (point.x - f64::from(client.x) - f64::from(geometry.origin_x)) * scale;
        let y = (point.y - f64::from(client.y) - f64::from(geometry.origin_y)) * scale;
        ensure!(
            x >= 0.0 && y >= 0.0 && x < f64::from(geometry.width) && y < f64::from(geometry.height),
            "the agent's pointer cannot leave the window it controls"
        );
        self.agent_input(
            session,
            window,
            geometry,
            vec![WindowInput::Motion {
                x: x as u32,
                y: y as u32,
            }],
        )?;
        if let Some(control) = self.controls.last_mut() {
            control.agent = Some(point);
        }
        Ok(())
    }

    /// The agent's pointer glides to `to` as the hand's does, along a
    /// straighter line: an agent places its pointer, it does not swing it.
    fn agent_glide(&mut self, to: Point, over: Option<Duration>) -> Result<()> {
        let (session, window, geometry, client) = self.controlled()?;
        let from = self.control()?.agent.unwrap_or(Point {
            x: f64::from(client.x) + f64::from(client.width) / 2.0,
            y: f64::from(client.y) + f64::from(client.height) / 2.0,
        });
        let distance = (to.x - from.x).hypot(to.y - from.y);
        let over = over.unwrap_or_else(|| {
            let millis = 220.0 + 90.0 * (1.0 + distance / 24.0).log2();
            Duration::from_secs_f64(millis.clamp(220.0, 800.0) / 1000.0)
        });
        let start = self.at;
        let end = start + over;
        self.run_frames_until(end, |player, time| {
            if time <= start {
                return Ok(());
            }
            let share = Ease::IN_OUT.at((time - start).as_secs_f64() / over.as_secs_f64());
            player.agent_motion(
                &session,
                window,
                geometry,
                client,
                Point {
                    x: from.x + (to.x - from.x) * share,
                    y: from.y + (to.y - from.y) * share,
                },
            )
        })?;
        self.agent_motion(&session, window, geometry, client, to)?;
        self.at = end;
        Ok(())
    }

    fn agent_click(&mut self) -> Result<()> {
        let (session, window, geometry, _) = self.controlled()?;
        self.agent_input(
            &session,
            window,
            geometry,
            vec![WindowInput::Button {
                button: AGENT_PRIMARY,
                pressed: true,
            }],
        )?;
        self.at += CLICK_HOLD;
        self.run_until(self.at)?;
        self.agent_input(
            &session,
            window,
            geometry,
            vec![WindowInput::Button {
                button: AGENT_PRIMARY,
                pressed: false,
            }],
        )?;
        self.at += Duration::from_millis(120);
        Ok(())
    }

    fn agent_key(&mut self, chord: &KeyChord) -> Result<()> {
        let (session, window, geometry, _) = self.controlled()?;
        let mut events: Vec<WindowInput> = chord
            .modifiers
            .iter()
            .chain([&chord.key])
            .map(|code| WindowInput::Key {
                code: *code,
                pressed: true,
            })
            .collect();
        events.extend(
            [&chord.key]
                .into_iter()
                .chain(chord.modifiers.iter().rev())
                .map(|code| WindowInput::Key {
                    code: *code,
                    pressed: false,
                }),
        );
        self.agent_input(&session, window, geometry, events)?;
        self.at += KEY_TIME;
        Ok(())
    }

    fn agent_type(&mut self, text: &str, cadence: Duration) -> Result<()> {
        let (session, window, geometry, _) = self.controlled()?;
        for character in text.chars() {
            self.run_until(self.at)?;
            self.window_request(
                &session,
                WindowSessionCommand::Operate {
                    request: WindowOperation::TypeText {
                        window,
                        geometry,
                        text: character.to_string(),
                    },
                },
            )?;
            let share = 0.85 + 0.3 * self.random();
            self.at += cadence.mul_f64(share);
        }
        Ok(())
    }

    fn agent_scroll(&mut self, notches: i32, over: Duration) -> Result<()> {
        let (session, window, geometry, _) = self.controlled()?;
        let count = notches.unsigned_abs();
        let start = self.at;
        for notch in 0..count {
            self.at = start + over * notch / count;
            self.run_until(self.at)?;
            self.agent_input(
                &session,
                window,
                geometry,
                vec![WindowInput::Scroll {
                    horizontal: 0,
                    vertical: notches.signum(),
                }],
            )?;
        }
        self.at = start + over;
        Ok(())
    }

    /// The hand clicks into the controlled window and so takes its input
    /// back: Take Over pauses the agent's.
    fn take_back(&mut self, target: Option<&Target>) -> Result<()> {
        let (session, _, _, client) = self.controlled()?;
        let to = match target {
            Some(target) => self.target(target)?,
            None => Point {
                x: f64::from(client.x) + f64::from(client.width) / 2.0,
                y: f64::from(client.y) + f64::from(client.height) / 2.0,
            },
        };
        self.glide(to, None, Ease::IN_OUT)?;
        self.at += Duration::from_millis(60);
        self.run_until(self.at)?;
        self.button(Button::Primary, true)?;
        self.at += CLICK_HOLD;
        self.run_until(self.at)?;
        self.button(Button::Primary, false)?;
        let state = self
            .window_request(&session, WindowSessionCommand::Inspect)?
            .state;
        ensure!(
            state.phase == "paused",
            "the hand's click did not take the window back: Take Over is {}",
            state.phase
        );
        let chat = self.control()?.chat.clone();
        self.show_control(&chat, &session)?;
        self.at += Duration::from_millis(120);
        Ok(())
    }

    /// Hands the Mutator a line of the script only it plays, at this instant,
    /// with the line's number for what it reports.
    fn cue(&mut self, cue: &serde_json::Value) -> Result<()> {
        ensure!(
            self.mutator_started,
            "the Mutator answers only once it runs: open it first"
        );
        let mut cue = cue.clone();
        cue["line"] = serde_json::json!(self.line);
        self.footage.cue(&cue.to_string());
        Ok(())
    }

    /// Applies appearance changes via the appearance service and waits with the clock paused until
    /// desktop, background, skin, and all footage apps absorb them, so the change always shows on
    /// the exact next frame.
    fn change_appearance(&mut self, choices: &[(String, serde_json::Value)]) -> Result<()> {
        use seeddesk_ui::appearance::service::{exchange, Operation, Reply, Request};
        self.wake_applications()?;
        let store = seeddesk_ui::appearance::Store::new(
            seeddesk_ui::appearance::directory_for_home(self.session.directory().join("home")),
        );
        let previous = store.load().map_err(anyhow::Error::msg)?;
        let preferences = preferences_with(&previous.preferences, choices)?;
        let session = &mut self.session;
        let reply = exchange(
            Operation::Apply {
                expected: previous.revision,
                preferences,
            },
            |operation| {
                let request = serde_json::to_vec(&Request::new(operation))?;
                let call = session.call_desktop_service_as_application(APPEARANCE_CALLER, &request);
                anyhow::Ok(serde_json::from_slice::<Reply>(&session.answer(&call))?)
            },
            || true,
        )?;
        let saved = match reply {
            Reply::Saved { snapshot } => snapshot,
            other => bail!("the desktop did not save the appearance: {other:?}"),
        };
        self.await_background(Some(&saved));
        self.footage
            .cue(&serde_json::json!({"appearance": saved.revision}).to_string());
        self.fence()
    }

    /// Waits for converged broker theme access and background preparation (off-clock) rather than
    /// target settling (on-clock); `saved` is `None` at startup where there is no Apply receipt
    /// and a background may lack an appearance observation.
    fn await_background(&mut self, saved: Option<&seeddesk_ui::appearance::Snapshot>) {
        self.session.wait_for(
            "the desktop to show the appearance, its background prepared",
            |session| {
                let access_before = session.runtime.wayland.desktop_theme_access.clone();
                let inventory = session.ui_inventory();
                background_adoption_ready(
                    access_before.as_ref(),
                    session.runtime.wayland.desktop_theme_access.as_ref(),
                    session.runtime.active_desktop_theme_access(),
                    session.runtime.desktop_work_idle(),
                    &inventory,
                    saved,
                )
            },
        );
    }

    /// Toggles Bluetooth like BlueZ and waits with the clock paused until the bar updates, ensuring
    /// the change appears on the exact next frame.
    fn switch_bluetooth(&mut self, on: bool) -> Result<()> {
        self.run_until(self.at)?;
        let since = self
            .session
            .clock()
            .elapsed()
            .saturating_sub(self.radios_read);
        ensure!(
            since >= machine::READ_INTERVAL,
            "Bluetooth is switched {:.2} s after the bar last read the machine's radios; \
             it reads them at most every {} s, so wait that long before this line",
            since.as_secs_f64(),
            machine::READ_INTERVAL.as_secs_f64()
        );
        self.wake_applications()?;
        self.machine
            .as_ref()
            .context("the script's machine has no Bluetooth adapter")?
            .switch_bluetooth(on)?;
        await_labels(
            &mut self.session,
            "the bar to show Bluetooth switched",
            &[machine::bluetooth_label(on).to_owned()],
        );
        self.radios_read = self.session.clock().elapsed();
        self.fence()
    }

    fn note_key(&mut self, key: String, modifiers: &[u32]) {
        self.sidecar.keys.push(sidecar::Key {
            key,
            modifiers: modifiers
                .iter()
                .map(|code| keyboard::modifier_name(*code))
                .collect(),
            time: self.at.as_secs_f64(),
        });
    }

    /// The key and modifiers that type `character` on the script's keyboard.
    /// The parser checked what a script types itself; the name of a program
    /// it opens is only read here.
    fn stroke(&self, character: char) -> Result<Stroke> {
        self.script.keyboard.typed(character).with_context(|| {
            format!(
                "the {} keyboard cannot type {character:?}",
                self.script.keyboard.layout
            )
        })
    }

    fn press_chord(&mut self, chord: &KeyChord) -> Result<()> {
        let name = chord
            .spelled
            .rsplit('+')
            .next()
            .unwrap_or(&chord.spelled)
            .to_lowercase();
        self.note_key(name, &chord.modifiers);
        if chord.modifiers.is_empty() {
            self.session.tap(chord.key);
        } else {
            self.session.chord(&chord.modifiers, chord.key);
        }
        self.taken_in()?;
        self.follow_the_pointer();
        Ok(())
    }

    /// Holds the chord down while advancing frames for `held`, capturing continuous held-key
    /// behavior (such as Mouse Keys pointer acceleration).
    fn hold_chord(&mut self, chord: &KeyChord, held: Duration) -> Result<()> {
        let name = chord
            .spelled
            .rsplit('+')
            .next()
            .unwrap_or(&chord.spelled)
            .to_lowercase();
        self.note_key(name, &chord.modifiers);
        for modifier in &chord.modifiers {
            self.session.key(*modifier, true);
        }
        self.session.key(chord.key, true);
        self.taken_in()?;
        self.at += held;
        self.run_until(self.at)?;
        self.session.key(chord.key, false);
        for modifier in chord.modifiers.iter().rev() {
            self.session.key(*modifier, false);
        }
        self.taken_in()?;
        self.follow_the_pointer();
        Ok(())
    }

    /// The hand goes on from where the pointer is: a key may have moved it,
    /// as the keypad does with Mouse Keys on.
    fn follow_the_pointer(&mut self) {
        self.pointer = self.session.runtime.model.pointer();
    }

    /// Fences with the clock paused until apps process the input and send requests (e.g. minimise,
    /// cursor change), preventing load-dependent 1-frame jitter between recordings.
    fn taken_in(&mut self) -> Result<()> {
        self.fence()
    }

    fn button(&mut self, button: Button, pressed: bool) -> Result<()> {
        let (code, name) = match button {
            Button::Primary => (PRIMARY_BUTTON, "primary"),
            Button::Secondary => (SECONDARY_BUTTON, "secondary"),
            Button::Middle => (MIDDLE_BUTTON, "middle"),
        };
        if pressed {
            ensure!(!self.held.contains(&code), "that button is already held");
            self.held.push(code);
        } else {
            ensure!(self.held.contains(&code), "that button is not held");
            self.held.retain(|held| *held != code);
        }
        self.session.pointer_button(code, pressed);
        self.taken_in()?;
        let time = self.at.as_secs_f64();
        if pressed {
            let at = self.to_video_point(self.pointer);
            self.sidecar.presses.push(sidecar::Press {
                button: name,
                time,
                released: None,
                at,
            });
        } else if let Some(press) = self
            .sidecar
            .presses
            .iter_mut()
            .rev()
            .find(|press| press.button == name && press.released.is_none())
        {
            press.released = Some(time);
        }
        Ok(())
    }

    /// Types `text` with a person's uneven rhythm around `cadence`: drawn
    /// from the script's seed, so the same script always types alike.
    fn type_text(&mut self, text: &str, cadence: Duration) -> Result<()> {
        let mut previous = None;
        for character in text.chars() {
            self.run_until(self.at)?;
            let stroke = self.stroke(character)?;
            let modifiers = stroke.modifiers();
            let key = stroke.key;
            self.note_key(keyboard::character_name(character), &modifiers);
            match self.typing {
                Typing::AsTyped | Typing::ToStoppedApplications => {
                    self.session.chord(&modifiers, key);
                    self.taken_in()?;
                }
                Typing::EachAnswered => {
                    let presses = modifiers.iter().copied().chain([key]);
                    let releases = [key].into_iter().chain(modifiers.iter().rev().copied());
                    for (code, pressed) in presses
                        .map(|code| (code, true))
                        .chain(releases.map(|code| (code, false)))
                    {
                        self.session.key(code, pressed);
                        self.fence()?;
                    }
                }
            }
            let mut share = 0.65 + 0.7 * self.random();
            if character == ' ' || character.is_ascii_punctuation() {
                share *= 1.25;
            }
            if previous == Some(character) {
                share *= 0.8;
            }
            previous = Some(character);
            self.at += cadence.mul_f64(share);
        }
        Ok(())
    }

    fn open(&mut self, label: &str) -> Result<()> {
        self.note_key("super".into(), &[]);
        self.session.tap(keyboard::LEFT_META);
        self.taken_in()?;
        self.at += Duration::from_millis(420);
        self.run_until(self.at)?;
        self.type_text(&label.to_lowercase(), Duration::from_millis(95))?;
        let entry = Target::Control {
            role: "menu_item".into(),
            label: label.into(),
            within: None,
            offset: (0.0, 0.0),
        };
        self.wait_for(&entry, Duration::from_secs(3))?;
        self.at += Duration::from_millis(300);
        self.run_until(self.at)?;
        let before = self.session.launches().len();
        self.note_key("enter".into(), &[]);
        self.session.tap(keyboard::ENTER);
        self.at += KEY_TIME;
        ensure!(
            self.session.launches()[before..]
                .iter()
                .any(|launch| matches!(launch, HeadlessLaunch::Started(_))),
            "Enter in the Start menu launched nothing for {label}"
        );
        // The program Enter launched is started, and the Start menu taken
        // away, with the next frame's answers: none of the applications
        // already running is asked anything by this Enter.
        Ok(())
    }

    fn wait_for(&mut self, target: &Target, within: Duration) -> Result<Point> {
        let deadline = self.at + within;
        loop {
            self.run_until(self.at)?;
            if let Some(point) = self.find(target)? {
                return Ok(point);
            }
            if self.at >= deadline {
                bail!(
                    "{} did not appear within {within:?}{}",
                    describe(target),
                    self.candidates(target)
                );
            }
            self.at = self.frame_time(self.frame).min(deadline);
        }
    }

    fn target(&mut self, target: &Target) -> Result<Point> {
        match self.find(target)? {
            Some(point) => Ok(point),
            None => bail!(
                "{} is not on the screen{}",
                describe(target),
                self.candidates(target)
            ),
        }
    }

    fn find(&mut self, target: &Target) -> Result<Option<Point>> {
        Ok(match target {
            Target::Point { x, y } => Some(Point { x: *x, y: *y }),
            Target::Window {
                title,
                offset,
                containing,
            } => {
                let found = self
                    .session
                    .runtime
                    .wayland
                    .windows
                    .iter()
                    .filter(|window| {
                        window.mapped
                            && window.presentation.shown
                            && window.shell.alive()
                            && if *containing {
                                window.shell.title().contains(title.as_str())
                            } else {
                                window.shell.title() == *title
                            }
                    })
                    .map(|window| window.rectangle)
                    .collect::<Vec<_>>();
                ensure!(
                    found.len() <= 1,
                    "{} windows are titled {}{title:?}",
                    found.len(),
                    if *containing { "with " } else { "" }
                );
                found.first().map(|rectangle| Point {
                    x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0 + offset.0,
                    y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0 + offset.1,
                })
            }
            Target::Control {
                role,
                label,
                within,
                offset,
            } => {
                let found = self
                    .visible_controls()?
                    .into_iter()
                    .filter(|control| {
                        control.role == *role
                            && control.label == *label
                            && within.as_ref().is_none_or(|within| control.within(within))
                    })
                    .collect::<Vec<_>>();
                ensure!(
                    found.len() <= 1,
                    "{} controls are {}; name the window or application with `in`",
                    found.len(),
                    describe(target)
                );
                found.first().map(|control| Point {
                    x: control.middle.x + offset.0,
                    y: control.middle.y + offset.1,
                })
            }
        })
    }

    fn visible_controls(&mut self) -> Result<Vec<Seen>> {
        let inventory = self.inventory()?;
        let windows = self
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .filter(|window| window.mapped && window.presentation.shown && window.shell.alive())
            .map(|window| {
                (
                    window.id,
                    window.shell.title().to_string(),
                    window.rectangle,
                )
            })
            .collect::<Vec<_>>();
        let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
        let mut seen = Vec::new();
        for source in &inventory.sources {
            for node in &source.nodes {
                let Some(first) = node.region.spans.iter().find(|span| span.coverage > 0) else {
                    continue;
                };
                let (x, y) = (first.rectangle.x / unit, first.rectangle.y / unit);
                let titles = windows
                    .iter()
                    .filter(|(id, _, rectangle)| match source.window {
                        Some(window) => window == *id,
                        None => {
                            (rectangle.x..rectangle.x + rectangle.width).contains(&x)
                                && (rectangle.y..rectangle.y + rectangle.height).contains(&y)
                        }
                    })
                    .map(|(_, title, _)| title.clone())
                    .collect();
                seen.push(Seen {
                    source: if source.window.is_none() {
                        "desktop".to_owned()
                    } else {
                        source.application_id.clone()
                    },
                    application: source.application_id.clone(),
                    titles,
                    role: node.role.clone(),
                    label: node.label.clone(),
                    middle: centre(node),
                });
            }
        }
        Ok(seen)
    }

    fn candidates(&mut self, target: &Target) -> String {
        let Target::Control {
            role,
            label,
            within,
            ..
        } = target
        else {
            return String::new();
        };
        let mut seen = match self.visible_controls() {
            Ok(seen) => seen,
            Err(error) => {
                return format!("; and what the screen shows could not be read: {error:#}")
            }
        };
        seen.sort_by_key(|control| {
            within
                .as_ref()
                .is_some_and(|within| !control.within(within))
        });
        let mut alike = seen
            .iter()
            .filter(|control| control.role != *role && control.label == *label)
            .chain(seen.iter().filter(|control| control.role == *role))
            .map(|control| {
                format!(
                    "\n  {} {} {:?} in {}",
                    control.source,
                    control.role,
                    control.label,
                    match control.titles.as_slice() {
                        [] => "no window".to_owned(),
                        titles => titles
                            .iter()
                            .map(|title| format!("{title:?}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                    }
                )
            })
            .collect::<Vec<_>>();
        if alike.is_empty() {
            return format!("; the screen shows no {role} and nothing labelled {label:?}");
        }
        let more = alike.len().saturating_sub(CANDIDATES);
        alike.truncate(CANDIDATES);
        let mut listed = format!("; the screen shows:{}", alike.concat());
        if more > 0 {
            listed.push_str(&format!("\n  and {more} more"));
        }
        listed
    }

    fn move_to(&mut self, point: Point) {
        self.pointer = point;
        self.session.move_pointer(point);
    }

    /// Glides the hand to `to` along a slight arc, as a wrist moves a mouse,
    /// placing it on every frame on the way.
    fn glide(&mut self, to: Point, over: Option<Duration>, ease: Ease) -> Result<()> {
        let from = self.pointer;
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let distance = dx.hypot(dy);
        if distance < 0.5 {
            self.move_to(to);
            return self.taken_in();
        }
        let over = over.unwrap_or_else(|| {
            let millis = 260.0 + 110.0 * (1.0 + distance / 24.0).log2();
            Duration::from_secs_f64(millis.clamp(260.0, 1000.0) / 1000.0)
        });
        let bow = (distance * 0.06).min(40.0) * if self.random() < 0.5 { -1.0 } else { 1.0 };
        let (nx, ny) = (-dy / distance, dx / distance);
        let start = self.at;
        let end = start + over;
        self.run_frames_until(end, |player, time| {
            if time <= start {
                return Ok(());
            }
            let share = ease.at((time - start).as_secs_f64() / over.as_secs_f64());
            let arc = bow * (std::f64::consts::PI * share).sin();
            player.move_to(Point {
                x: from.x + dx * share + nx * arc,
                y: from.y + dy * share + ny * arc,
            });
            Ok(())
        })?;
        self.move_to(to);
        self.at = end;
        self.taken_in()
    }

    /// The next of the script's own reproducible numbers, in `[0, 1)`.
    fn random(&mut self) -> f64 {
        // SplitMix64.
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// The most controls a target's miss lists.
const CANDIDATES: usize = 20;

struct Seen {
    /// `desktop` for the shell's own, otherwise the application's id.
    source: String,
    application: String,
    /// The windows it stands in: its own, or for a desktop control the
    /// windows whose frame it lies within.
    titles: Vec<String>,
    role: String,
    label: String,
    middle: Point,
}

impl Seen {
    fn within(&self, within: &str) -> bool {
        self.application == within || self.titles.iter().any(|title| title == within)
    }
}

fn describe(target: &Target) -> String {
    match target {
        Target::Point { x, y } => format!("the point {x},{y}"),
        Target::Window {
            title,
            containing: true,
            ..
        } => format!("the window whose title contains {title:?}"),
        Target::Window { title, .. } => format!("the window {title:?}"),
        Target::Control {
            role,
            label,
            within: Some(within),
            ..
        } => format!("the {role} {label:?} in {within}"),
        Target::Control { role, label, .. } => format!("the {role} {label:?}"),
    }
}

/// When the Mutator's repository's commits were made: the session's own
/// start (`2026-01-01T12:00:00Z`, or the script's `clock`), as Git reads it.
pub(super) fn git_date(script: &Script) -> String {
    script::utc_text(script.clock.unwrap_or(crate::clock::HARNESS_WALL_START))
}

/// Checks whether broker theme access converged (`access_before == access_after == active_access`),
/// desktop work is idle, and every adopted background is past `"preparing"` (preventing a race
/// where `UiInventoryRequested` adopts a new theme before new `theme_access` arrives).
pub(super) fn background_adoption_ready(
    access_before: Option<&std::sync::Arc<crate::desktop_protocol::DesktopThemeAccess>>,
    access_after: Option<&std::sync::Arc<crate::desktop_protocol::DesktopThemeAccess>>,
    active_access: Option<&std::sync::Arc<crate::desktop_protocol::DesktopThemeAccess>>,
    desktop_work_idle: bool,
    inventory: &crate::widget_inspection::UiInventory,
    saved: Option<&seeddesk_ui::appearance::Snapshot>,
) -> bool {
    if access_after != access_before || access_after != active_access || !desktop_work_idle {
        return false;
    }
    let mut adopted = inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .filter_map(|node| match &node.value {
            Some(crate::widget_inspection::WidgetValue::Resource {
                namespace,
                identity,
                incarnation,
                complete: true,
            }) if namespace == "appearance.adopted" => Some((identity, incarnation)),
            _ => None,
        })
        .peekable();
    (saved.is_none() || adopted.peek().is_some())
        && adopted.all(|(identity, incarnation)| {
            incarnation != "preparing"
                && saved.is_none_or(|expected| {
                    serde_json::from_str::<seeddesk_ui::appearance::Snapshot>(identity)
                        .is_ok_and(|adopted| &adopted == expected)
                })
        })
}

pub(super) fn status_check_settled(inventory: &crate::widget_inspection::UiInventory) -> bool {
    !inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .any(|node| {
            matches!(
                node.label.as_str(),
                "Network: Checking the network"
                    | "Sound output: Checking sound"
                    | "Microphone: The sound server has not said whether a program is recording"
            ) || node
                .label
                .starts_with("Microphone: Checking the microphone")
        })
}

/// Waits for the bar's initial status probes so frame 0 does not depend on thread scheduling.
fn await_status_checked(session: &mut HeadlessSession) {
    session.wait_for(
        "the bar's initial network and sound checks to finish",
        |session| status_check_settled(&session.ui_inventory()),
    );
}
fn await_labels(session: &mut HeadlessSession, what: &str, labels: &[String]) {
    if labels.is_empty() {
        return;
    }
    session.wait_for(what, |session| {
        let inventory = session.ui_inventory();
        labels.iter().all(|label| {
            inventory
                .sources
                .iter()
                .flat_map(|source| &source.nodes)
                .any(|node| node.label == *label)
        })
    });
}

/// The application the recorder's appearance changes come from: Settings,
/// whose appearance page makes them.
const APPEARANCE_CALLER: &str = "settings";

fn appearance(choices: &[(String, serde_json::Value)]) -> Result<Vec<u8>> {
    let defaults = seeddesk_ui::appearance::Snapshot::default();
    let snapshot = seeddesk_ui::appearance::Snapshot {
        preferences: preferences_with(&defaults.preferences, choices)?,
        ..defaults
    };
    Ok(serde_json::to_vec(&snapshot)?)
}

/// Merges `choices` onto `preferences`, letting `Preferences` reject unknown fields because
/// default-valued fields (e.g. `screen_effects`) are omitted from serialized defaults.
pub(super) fn preferences_with(
    preferences: &seeddesk_ui::appearance::Preferences,
    choices: &[(String, serde_json::Value)],
) -> Result<seeddesk_ui::appearance::Preferences> {
    let mut preferences = serde_json::to_value(preferences)?;
    let fields = preferences
        .as_object_mut()
        .expect("preferences are an object");
    for (field, value) in choices {
        fields.insert(field.clone(), value.clone());
    }
    serde_json::from_value(preferences)
        .context("the script's appearance settings are not ones SeedDesk reads")
}

/// Sets atime/mtime on all files and dirs under `home` to `time` (skipping links, sockets, pipes)
/// so host clock timestamps don't break file-manager determinism.
pub(super) fn stamp_home(home: &Path, time: std::time::SystemTime) -> Result<()> {
    let times = std::fs::FileTimes::new()
        .set_accessed(time)
        .set_modified(time);
    let mut pending = vec![home.to_path_buf()];
    while let Some(path) = pending.pop() {
        let kind = std::fs::symlink_metadata(&path)?.file_type();
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        if kind.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
        // A folder's own time is set after what is in it was listed, which
        // reads it and changes nothing.
        std::fs::File::open(&path)
            .and_then(|file| file.set_times(times))
            .with_context(|| format!("stamp {}", path.display()))?;
    }
    Ok(())
}

/// Paths excluded by [`copy_checkout`] (`.git` and gitignored build/test/recording artifacts);
/// entries with `/` match from the checkout root, others match any directory name.
const NOT_OF_THE_CHECKOUT: [&str; 9] = [
    ".git",
    "target",
    "__pycache__",
    "/.artifacts",
    "/.claude",
    "/app-repositories",
    "/sdscheduler/build",
    "/tests/vm/cache",
    "/tests/vm/artifacts",
];

/// Copies `from` into `into` (skipping [`NOT_OF_THE_CHECKOUT`], links, sockets, pipes) because the
/// host checkout cannot be timestamp-mutated, whereas the copy is stamped by [`stamp_home`].
pub(super) fn copy_checkout(from: &Path, into: &Path) -> Result<()> {
    let mut pending = vec![std::path::PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let target = into.join(&relative);
        std::fs::create_dir_all(&target).with_context(|| format!("make {}", target.display()))?;
        let source = from.join(&relative);
        for entry in
            std::fs::read_dir(&source).with_context(|| format!("read {}", source.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            let inner = relative.join(&name);
            let left_out = NOT_OF_THE_CHECKOUT
                .iter()
                .any(|left| match left.strip_prefix('/') {
                    Some(path) => inner == Path::new(path),
                    None => name == *left,
                });
            if left_out {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(inner);
            } else if kind.is_file() {
                std::fs::copy(entry.path(), target.join(&name))
                    .with_context(|| format!("copy {}", entry.path().display()))?;
            }
        }
    }
    Ok(())
}

/// Asset-repository apps declared by a script (absent from the main build catalog) with their
/// footage executables, written beside the script by `make footage`.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub(in crate::compositor) struct RepositoryApps {
    pub(in crate::compositor) applications: Vec<crate::desktop_protocol::RepositoryApplication>,
    pub(in crate::compositor) executables: std::collections::BTreeMap<String, std::path::PathBuf>,
    /// The browser `scripts/footage_browser.py` fetched, when the script
    /// declares it.
    #[serde(default)]
    pub(in crate::compositor) browser: Option<BrowserBuild>,
}

fn real_now() -> std::time::Instant {
    #[allow(clippy::disallowed_methods)]
    // real time: exempt the browser runs on the machine's clock, never the
    // harness's, so only it says when a frame of the browser is due; such a
    // recording says it is not exact
    std::time::Instant::now()
}

#[derive(Clone, Debug, serde::Deserialize)]
pub(in crate::compositor) struct BrowserBuild {
    pub(in crate::compositor) executable: std::path::PathBuf,
    pub(in crate::compositor) icon: std::path::PathBuf,
}

fn browser_entry(
    catalog: &[crate::desktop_protocol::RepositoryApplication],
    repository_apps: &RepositoryApps,
) -> Result<crate::desktop_protocol::RepositoryApplication> {
    let build = repository_apps
        .browser
        .as_ref()
        .context("no browser was fetched; `make footage` fetches it for `app browser`")?;
    let mut entry = catalog
        .iter()
        .find(|application| application.id == "calculator")
        .context("the built app catalog has no calculator to shape the browser's entry on")?
        .clone();
    entry.id = BROWSER.into();
    entry.title = "Chromium".into();
    entry.description = "Web browser".into();
    entry.keywords = vec!["browser".into(), "web".into(), "internet".into()];
    entry.locales.clear();
    // The catalog names every app's artifact after it.
    entry.artifact = format!("app-{BROWSER}");
    entry.repository = None;
    entry.icon_png = std::fs::read(&build.icon)
        .with_context(|| format!("read the browser's icon {}", build.icon.display()))?;
    entry.width = 1280;
    entry.height = 800;
    // Nothing of Calculator's own: no files, places, capabilities or
    // keyboard arrangements of its.
    entry.background = false;
    entry.open_path = false;
    entry.command_argv = false;
    entry.xwayland = false;
    entry.type_ahead = false;
    entry.noninteractive = false;
    entry.unlisted = false;
    entry.open_types.clear();
    entry.open_extensions.clear();
    entry.places.clear();
    entry.capabilities = Default::default();
    Ok(entry)
}

impl RepositoryApps {
    pub(in crate::compositor) fn beside(directory: &Path) -> Result<Self> {
        let path = directory.join(REPOSITORY_APPS_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("read the repository apps {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("read the repository apps {}", path.display()))
            }
        }
    }
}

pub(in crate::compositor) fn catalog() -> Result<Vec<crate::desktop_protocol::RepositoryApplication>>
{
    #[derive(serde::Deserialize)]
    struct Catalog {
        applications: Vec<crate::desktop_protocol::RepositoryApplication>,
    }
    let path = std::env::var_os("SEEDDESK_APP_CATALOG_JSON")
        .context("the test runner names the built app catalog in SEEDDESK_APP_CATALOG_JSON")?;
    let catalog: Catalog = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read the app catalog {path:?}"))?,
    )
    .context("the built app catalog")?;
    Ok(catalog.applications)
}

/// TZ forced on recorded apps (`UTC0`): the harness bar always renders UTC (`headless/time.rs`), so
/// apps using the host timezone would disagree with it.
pub(super) const APP_TIME_ZONE: &str = "UTC0";

/// Resolves the program for `app`: uses the newest loaded-preview `change` build if any, otherwise
/// the base footage build, with `TZ` set to [`APP_TIME_ZONE`].
pub(super) fn footage_program(
    app: &App,
    script: &Script,
    failure: &Path,
    repository_apps: &RepositoryApps,
    previews: &[String],
) -> Result<ClientProgram> {
    Ok(footage_build(app, script, failure, repository_apps, previews)?.env("TZ", APP_TIME_ZONE))
}

fn footage_build(
    app: &App,
    script: &Script,
    failure: &Path,
    repository_apps: &RepositoryApps,
    previews: &[String],
) -> Result<ClientProgram> {
    if app.repository.is_some() {
        return Ok(ClientProgram::executable(
            repository_apps
                .executables
                .get(&app.id)
                .with_context(|| format!("no footage build of {} was named", app.id))?
                .clone(),
        ));
    }
    if app.id != MUTATOR {
        let program = ClientProgram::executable(match changed_build(script, &app.id, previews) {
            Some(number) => changed_footage_executable(&app.id, number),
            None => footage_executable(&app.id),
        });
        if app.id == script::SEEDTERM {
            return sealed_shell(program, script, failure);
        }
        if app.id == script::SETTINGS && !script.saved_builds.is_empty() {
            return Ok(program.env(SAVED_BUILDS_VARIABLE, saved_builds_answer(script)));
        }
        return Ok(program);
    }
    // The Mutator's test executable, which `build-rust-mutator` builds and
    // records, in its footage role; it reaches no host, guardian or provider
    // and runs on the recorder's clock.
    let (executable, libraries) = recorded_executable(MUTATOR, "bin", "seeddesk-mutator")
        .context("build the Mutator's tests with `make job ID=build-rust-mutator`")?;
    Ok(ClientProgram::executable(executable)
        .arg("--exact")
        .arg(MUTATOR_ROLE)
        .arg("--include-ignored")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env("LD_LIBRARY_PATH", libraries)
        .env(
            "SEEDDESK_BUILD_ID",
            std::env::var_os("SEEDDESK_BUILD_ID")
                .context("the test runner names the build in SEEDDESK_BUILD_ID")?,
        )
        // It runs inside this sealed test, as one of its processes, and
        // so seals nothing again.
        .env(
            seeddesk_test_seal::SEALED_TEST_ENV,
            std::env::var_os(seeddesk_test_seal::SEALED_TEST_ENV)
                .context("the recorder runs sealed")?,
        )
        .env("SEEDDESK_MUTATOR_RENDERER", "software")
        .env(
            "SEEDDESK_FOOTAGE_MUTATOR_SCENE",
            serde_json::to_string(&serde_json::json!({
                "chats": script.chats,
                "new_chats": script.new_chats,
                "reviews": script.reviews,
                "maintainer_mode": script.maintainer_mode.is_some(),
                "manager": script.manager,
                "pool": script.pool,
            }))?,
        )
        // The checkout recorded, whose declared jobs and tracked files the
        // Test Jobs page lists, as it lists a person's canonical checkout's.
        .env("SEEDDESK_FOOTAGE_SOURCE", env!("CARGO_MANIFEST_DIR"))
        .env("SEEDDESK_FOOTAGE_FAILURE", failure)
        .env(
            "SEEDDESK_FOOTAGE_DIRECTORY",
            failure.parent().context("the recording's directory")?,
        )
        // The commits of the repository it shows the chats of carry the
        // session's time, so their ids are the same in every recording.
        .env("GIT_AUTHOR_DATE", git_date(script))
        .env("GIT_COMMITTER_DATE", git_date(script)))
}

/// The test executable of target `name` that `record`'s build job compiled,
/// and the libraries it loads, as a child finds them.
pub(super) fn recorded_executable(
    record: &str,
    kind: &str,
    name: &str,
) -> Result<(std::path::PathBuf, std::ffi::OsString)> {
    #[derive(serde::Deserialize)]
    struct Record {
        executables: Vec<Executable>,
        library_paths: Vec<std::path::PathBuf>,
        target_directory: std::path::PathBuf,
    }
    #[derive(serde::Deserialize)]
    struct Executable {
        executable: std::path::PathBuf,
        kind: String,
        name: String,
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-jobs/rust")
        .join(format!("{record}.json"));
    let record: Record = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("read {}", path.display()))?;
    let executable = record
        .executables
        .into_iter()
        .find(|executable| executable.kind == kind && executable.name == name)
        .with_context(|| format!("{} records no test executable of {name}", path.display()))?;
    let libraries = record
        .library_paths
        .iter()
        .chain([&record.target_directory.join("release/deps")])
        .map(|path| path.as_os_str().to_owned())
        .collect::<Vec<_>>()
        .join(std::ffi::OsStr::new(":"));
    Ok((executable.executable, libraries))
}

/// Where SeedTerm's sealed shell is described for it, in the session's
/// directory beside the failure file.
pub(super) const SHELL_FILE: &str = "footage-shell.json";
/// The machine's name SeedTerm's prompt shows, in place of the recording
/// machine's.
pub(super) const HOST: &str = "seeddesk";

/// Configures SeedTerm's sealed shell (`apps/seedterm/src/sealed_shell.rs`) with scripted command
/// outputs; no real programs run, so unscripted commands fail the typing line via `failure`.
fn sealed_shell(program: ClientProgram, script: &Script, failure: &Path) -> Result<ClientProgram> {
    let directory = failure.parent().context("the recording's directory")?;
    let file = directory.join(SHELL_FILE);
    seeddesk_atomic_file::write(
        &file,
        serde_json::to_vec(&serde_json::json!({
            "account": ACCOUNT,
            "host": HOST,
            "home": directory.join("home"),
            "directory": script.shell.directory,
            "commands": script.shell.commands,
        }))?,
    )
    .with_context(|| format!("write SeedTerm's shell to {}", file.display()))?;
    Ok(program
        .env("SEEDDESK_FOOTAGE_SHELL", file)
        .env("SEEDDESK_FOOTAGE_FAILURE", failure))
}

/// The variable Settings' Installations page reads the saved-build helper's
/// answer from in a recording (`apps/settings/src/pages/installations/footage.rs`).
pub(super) const SAVED_BUILDS_VARIABLE: &str = "SEEDDESK_FOOTAGE_SAVED_BUILDS";

/// Synthesizes `seeddesk-saved-build list --json` output with deterministic line-derived IDs,
/// assuming shared host package and login contracts so loading a build restarts SeedDesk in place.
pub(super) fn saved_builds_answer(script: &Script) -> String {
    let root_state = hex(&Sha256::digest(b"footage root state"));
    let saved_builds: Vec<_> = script
        .saved_builds
        .iter()
        .map(|saved_build| {
            let build_id = if saved_build.acceptance == "dirty" {
                format!("{}-dirty", saved_build.commit)
            } else {
                saved_build.commit.clone()
            };
            let is_active = saved_build.standing.is_some();
            serde_json::json!({
                "saved_build_id": hex(&Sha256::digest(
                    format!(
                        "footage saved build {} {} {}",
                        saved_build.line, saved_build.subject, saved_build.started
                    )
                    .as_bytes()
                )),
                "root_state_id": root_state,
                "first_ran_at": saved_build.started,
                "last_ran_at": saved_build.last_booted,
                "build_id": build_id,
                "commit_subject": saved_build.subject,
                "acceptance": saved_build.acceptance,
                "is_active": is_active,
                "is_pinned_loaded": saved_build.standing == Some(script::Standing::Loaded),
                "requires_root_switch": false,
                "root_state_available": true,
                "root_state_pending": false,
                "root_state_unverified": false,
                "in_live_session": true,
                "live_restart_supported": true,
                "spoken_login_contracts": crate::spawner::SPOKEN_LOGIN_CONTRACTS,
            })
        })
        .collect();
    serde_json::json!({
        "version": 1,
        "root_state_pending": false,
        "root_state_unverified": false,
        "in_live_session": true,
        "saved_builds": saved_builds,
    })
    .to_string()
}

/// The app's build made for footage: its release payload with the shared
/// toolkit's `footage` feature, which `make footage` builds beside the
/// ordinary payload and no production build ever selects.
pub(in crate::compositor) fn footage_executable(app: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/seeddesk-app-targets")
        .join(format!("{app}-footage"))
        .join("release")
        .join(app)
}

/// The number of the newest `change` to `app` whose chat's preview is
/// loaded, counted from 1 in script order as `make footage` numbers its
/// builds; none when no loaded preview changes the app.
pub(super) fn changed_build(script: &Script, app: &str, previews: &[String]) -> Option<usize> {
    script
        .changes
        .iter()
        .enumerate()
        .rev()
        .find(|(_, change)| change.app == app && previews.contains(&change.chat))
        .map(|(index, _)| index + 1)
}

/// The footage build of the `number`th `change` of the script, which
/// `make footage` builds from a copy of `app` with the change's diff applied.
pub(in crate::compositor) fn changed_footage_executable(
    app: &str,
    number: usize,
) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/seeddesk-app-targets")
        .join(format!("{app}-footage-change-{number}"))
        .join("release")
        .join(app)
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
