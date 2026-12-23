//! The theme's scenes at the session's own moments: the lock screen
//! arriving, the lock lifting, the session ending and the screens coming
//! back from sleep ([`seeddesk_ui::appearance::theme::scenes`]).
//!
//! A scene is decoration, and it is drawn so that it can never be anything
//! more:
//!
//! - The lock screen goes up exactly as it always did — the curtain, the
//!   exclusive plane and the keyboard taken from every window in the very
//!   answer that locks — and a lock scene is drawn over that curtain. It
//!   only ever covers the lock screen; it never shows what the curtain hides.
//! - An unlock scene starts only once the broker accepted the passphrase and
//!   the lock has already lifted, so it delays nothing the person asked for:
//!   the keyboard is theirs at once and the scene claims no press.
//! - The session's end waits for its scene only once every window has
//!   closed and every program has agreed, never while one could still ask
//!   about unsaved work, and never when the person chose to end it anyway.
//! - The lock prompt and shutdown controls are painted after the scene.
//!   Screenshots, recordings and shared screens never show a scene.
//! - Reduce motion and high contrast play none.
//!
//! A theme names a scene drawn here or writes a timeline of its own, which [`timeline`] draws. All
//! of the above holds for either alike: which one it is matters only once a frame is drawn.
//!
//! A scene is drawn afresh at every frame it runs, from plain rectangles of
//! the theme's own colours alone. During a lock or shutdown animation the
//! display and capture compositions are drawn separately. Idle frames
//! share their base again.
//!
//! None of it is kept across a reload: a generation taking over finds no
//! scene running, and plays none for a resume or a lock it did not see.

mod timeline;

use super::*;
use seeddesk_ui::appearance::motion::{blend, frame_micros};
use seeddesk_ui::appearance::skin::{self, Area, Painter};
use seeddesk_ui::appearance::theme::scenes::{Moment, Scene};
use seeddesk_ui::appearance::theme::{shell::ShellPalette, Color as ThemeColor, FaceRole};
pub(super) use timeline::draw_timeline;
#[cfg(test)]
pub(super) use timeline::{COVERAGE, FRAME_ELEMENTS, FRAME_STRAYS, SCREEN_ELEMENTS};

/// How long a resume waits for the screens to light before its scene is
/// given up: a screen that stays dark after waking is one nobody is
/// watching, and a scene played minutes later would mark nothing.
const RESUME_WAIT_MICROS: u64 = 2_000_000;

/// Hold duration for the ending scene's last frame after telling the broker to end the session; if
/// power-off is refused, the screen returns rather than staying dark.
const ENDED_HOLD_MICROS: u64 = 3_000_000;

#[derive(Clone, Debug)]
struct Playing {
    moment: Moment,
    scene: Scene,
    since: u64,
}

#[derive(Default)]
struct SessionScenes {
    /// The scenes' clock: every wake-up's elapsed time, summed.
    now: u64,
    playing: Option<Playing>,
    /// The broker's count of resumes when last looked at; nothing before
    /// the first look, so a reload plays no resume it did not see.
    resume_serial: Option<u64>,
    /// When a resume was seen whose screens have not lit yet.
    resume_since: Option<u64>,
    /// The shutdown transaction whose ending scene has started.
    ending: Option<u64>,
    /// The shutdown transaction whose ending scene has run, and when the
    /// session was then let end.
    ended: Option<(u64, u64)>,
}

thread_local! {
    static SCENES: RefCell<SessionScenes> = RefCell::new(SessionScenes::default());
}

/// The scene the theme plays at `moment`, unless the person asked for
/// reduced motion or high contrast.
fn chosen(moment: Moment) -> Option<Scene> {
    if seeddesk_ui::appearance::reduced_motion() || seeddesk_ui::appearance::high_contrast() {
        return None;
    }
    shell_theme().scenes.at(moment).cloned()
}

pub(super) fn begin_session_scene(moment: Moment) {
    let Some(scene) = chosen(moment) else {
        return;
    };
    SCENES.with(|scenes| {
        let scenes = &mut *scenes.borrow_mut();
        scenes.playing = Some(Playing {
            moment,
            scene,
            since: scenes.now,
        });
    });
}

/// Starts the lock scene only for user- or idle-triggered locks on a lit screen; broker-demanded
/// locks, sleep, and screen blanking play none since nobody would see it.
pub(super) fn begin_lock_scene(state: &DesktopState) {
    let generation = generation_state(state);
    let sleeping = matches!(
        generation.power.pending_purpose,
        Some(PendingPowerPurpose::Sleep(_))
    );
    if generation.locked() || sleeping || state.power.lock_required || !screens_lit(state) {
        return;
    }
    begin_session_scene(Moment::Lock);
}

fn screens_lit(state: &DesktopState) -> bool {
    use seeddesk_core::desktop_protocol::DisplayPower;
    state.power.display_power == DisplayPower::On
        && generation_state(state).power.blank_requested == DisplayPower::On
        && !state.power.preparing
}

pub(super) fn advance_session_scenes(elapsed_micros: u64) {
    SCENES.with(|scenes| {
        let scenes = &mut *scenes.borrow_mut();
        scenes.now = scenes.now.saturating_add(elapsed_micros);
        let now = scenes.now;
        // The session's ending scene keeps its last frame until the session
        // is let end; every other scene is gone once it has run.
        scenes.playing = scenes.playing.take().filter(|playing| {
            playing.moment == Moment::SessionEnd
                || now.saturating_sub(playing.since) < playing.scene.duration_micros()
        });
        if let Some((_, at)) = scenes.ended {
            if now.saturating_sub(at) >= ENDED_HOLD_MICROS {
                scenes.playing = scenes
                    .playing
                    .take()
                    .filter(|playing| playing.moment != Moment::SessionEnd);
            }
        }
    });
}

/// Holds session `transaction` end until its ending scene finishes (once everything else is done);
/// lets it end at once if the theme has no scene or reduced motion is enabled.
pub(super) fn session_end_scene_holds(transaction: u64) -> bool {
    let scene = chosen(Moment::SessionEnd);
    SCENES.with(|scenes| {
        let scenes = &mut *scenes.borrow_mut();
        if scenes.ended.is_some_and(|(ended, _)| ended == transaction) {
            return false;
        }
        let now = scenes.now;
        let running = scenes.playing.as_ref().filter(|playing| {
            playing.moment == Moment::SessionEnd && scenes.ending == Some(transaction)
        });
        match (running, scene) {
            (Some(playing), _)
                if now.saturating_sub(playing.since) < playing.scene.duration_micros() =>
            {
                true
            }
            (None, Some(scene)) if scenes.ending != Some(transaction) => {
                scenes.ending = Some(transaction);
                scenes.playing = Some(Playing {
                    moment: Moment::SessionEnd,
                    scene,
                    since: now,
                });
                true
            }
            _ => {
                scenes.ended = Some((transaction, now));
                false
            }
        }
    })
}

/// Watches for the machine waking, starts its scene once its screens light,
/// and asks for the next frame while a scene runs.
pub(super) fn settle_session_scenes(state: &mut DesktopState) {
    let serial = state.power.resume_serial;
    let lit = screens_lit(state);
    let (begin_resume, wait) = SCENES.with(|scenes| {
        let scenes = &mut *scenes.borrow_mut();
        let now = scenes.now;
        match scenes.resume_serial {
            Some(seen) if seen != serial => scenes.resume_since = Some(now),
            _ => {}
        }
        scenes.resume_serial = Some(serial);
        let mut begin = false;
        if let Some(since) = scenes.resume_since {
            if lit {
                scenes.resume_since = None;
                begin = true;
            } else if now.saturating_sub(since) >= RESUME_WAIT_MICROS {
                scenes.resume_since = None;
            }
        }
        let wait = scenes.resume_since.map(|since| {
            RESUME_WAIT_MICROS
                .saturating_sub(now.saturating_sub(since))
                .max(MIN_DESKTOP_WAKE_MICROS)
        });
        (begin, wait)
    });
    if begin_resume {
        begin_session_scene(Moment::Resume);
    }
    if let Some(wait) = wait {
        request_wake(state, wait);
    }
    let next = SCENES.with(|scenes| {
        let scenes = &*scenes.borrow();
        let playing = scenes.playing.as_ref()?;
        let elapsed = scenes.now.saturating_sub(playing.since);
        if elapsed < playing.scene.duration_micros() {
            Some(frame_micros())
        } else if playing.moment == Moment::SessionEnd {
            // Held on its last frame: the drive that lets the session end
            // looks once more, and a session that was not let end comes
            // back when the hold runs out.
            Some(match scenes.ended {
                Some((_, at)) => ENDED_HOLD_MICROS
                    .saturating_sub(scenes.now.saturating_sub(at))
                    .max(MIN_DESKTOP_WAKE_MICROS),
                None => frame_micros(),
            })
        } else {
            None
        }
    });
    if let Some(next) = next {
        request_wake(state, next);
    }
}

/// The scene running now, and how far through it is, from 0 to 1.
fn running(state: &DesktopState) -> Option<(Playing, f32)> {
    let (playing, elapsed, ending, ended) = SCENES.with(|scenes| {
        let scenes = &*scenes.borrow();
        scenes.playing.as_ref().map(|playing| {
            (
                playing.clone(),
                scenes.now.saturating_sub(playing.since),
                scenes.ending,
                scenes.ended,
            )
        })
    })?;
    let duration = playing.scene.duration_micros().max(1);
    if playing.moment == Moment::SessionEnd {
        // Drawn only while the session it ends is ending: everything else
        // done, or already let end. Anything that comes back to life — a
        // program opening a window again — is never covered by it.
        let generation = generation_state(state);
        let closing = match generation.shutdown.as_ref() {
            Some(ShutdownState::Running(transaction)) => {
                Some(transaction.transaction) == ending
                    && shutdown_transaction_complete(state, transaction)
            }
            _ => false,
        };
        let let_end = ended.is_some_and(|(transaction, _)| Some(transaction) == ending);
        if !closing && !let_end {
            return None;
        }
    } else if elapsed >= duration {
        return None;
    }
    Some((playing, (elapsed as f32 / duration as f32).clamp(0.0, 1.0)))
}

pub(super) fn session_scene_active(state: &DesktopState) -> bool {
    running(state).is_some()
}

#[cfg(test)]
pub(super) fn session_scene_running(state: &DesktopState) -> Option<Moment> {
    running(state).map(|(playing, _)| playing.moment)
}

pub(super) fn push_session_scene(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some((playing, progress)) = running(state) else {
        return;
    };
    let theme = shell_theme();
    let inks = Inks::of(&theme.palette.shell);
    let facts = SceneFacts::of(state, playing.moment);
    let font = ShellFont::of(FaceRole::Monospace, theme.typography.shell.body);
    let shown = |index: usize| {
        state
            .displays
            .get(index)
            .is_none_or(|display| display.mirror_of.is_none())
    };
    let screens = (0..state.outputs.len())
        .filter(|&index| shown(index))
        .count();
    for (index, output) in state.outputs.iter().copied().enumerate() {
        if !shown(index) {
            continue;
        }
        let stage = Stage {
            outputs: &state.outputs,
            grid: OutputGrid::of(state, index),
            screen: area(output),
            screens,
            progress,
            fade_back: playing.moment != Moment::SessionEnd,
            inks: &inks,
            facts: &facts,
            font,
        };
        draw_timeline(elements, &stage, &playing.scene.timeline);
    }
}

/// One screen of one frame of a scene.
pub(super) struct Stage<'a> {
    /// Every screen. What a scene draws is cut to these, not to its own screen.
    pub(super) outputs: &'a [Rect],
    pub(super) grid: OutputGrid,
    pub(super) screen: Area,
    /// How many screens share the frame.
    pub(super) screens: usize,
    pub(super) progress: f32,
    /// Whether the scene ends by uncovering what stands under it.
    pub(super) fade_back: bool,
    pub(super) inks: &'a Inks,
    pub(super) facts: &'a SceneFacts,
    /// The face readouts are typed in.
    pub(super) font: ShellFont,
}

impl<'a> Stage<'a> {
    fn painter<'b>(&self, elements: &'b mut Vec<SolidSceneElement>) -> ScenePainter<'b>
    where
        'a: 'b,
    {
        ScenePainter::solids(elements, self.grid).clipped_to(self.outputs)
    }
}

/// All a scene is told of the session.
pub(super) struct SceneFacts {
    pub(super) screens: usize,
    pub(super) windows: usize,
    /// Whether a scene is kept from saying how many windows there are: anybody may be standing
    /// before a locked screen, or one whose session is ending.
    pub(super) withheld: bool,
}

impl SceneFacts {
    fn of(state: &DesktopState, moment: Moment) -> Self {
        Self {
            screens: state
                .displays
                .iter()
                .filter(|display| display.mirror_of.is_none())
                .count()
                .max(state.outputs.len().min(1)),
            windows: state.windows.iter().filter(|window| window.mapped).count(),
            withheld: matches!(moment, Moment::Lock | Moment::SessionEnd)
                || exclusive_or_auth(state)
                || generation_state(state).shutdown.is_some(),
        }
    }
}

/// The colours a scene is drawn in: the theme's curtain and its rules, its
/// panels and their outline, its words, the ring round the window holding
/// the keyboard and the warm face its controls light to.
pub(super) struct Inks {
    curtain: ThemeColor,
    rule: ThemeColor,
    panel: ThemeColor,
    edge: ThemeColor,
    text: ThemeColor,
    focus: ThemeColor,
    warm: ThemeColor,
    amethyst: ThemeColor,
    emerald: ThemeColor,
    ruby: ThemeColor,
    amber: ThemeColor,
}

impl Inks {
    pub(super) fn of(palette: &ShellPalette) -> Self {
        Self {
            curtain: palette.curtain,
            rule: palette.curtain_rule,
            panel: palette.panel,
            edge: palette.panel_edge,
            text: palette.text,
            focus: palette.focus_border,
            warm: palette.title_button_hover,
            amethyst: palette.remote_control,
            emerald: palette.status_active,
            ruby: palette.status.error,
            amber: palette.status.warning,
        }
    }

    /// The darker of the theme's words and its curtain: the dark a room's
    /// lights go down to.
    fn dark(&self) -> ThemeColor {
        let luma = |color: ThemeColor| {
            let [red, green, blue, _] = color.to_rgba();
            u32::from(red) * 299 + u32::from(green) * 587 + u32::from(blue) * 114
        };
        if luma(self.text) <= luma(self.curtain) {
            self.text
        } else {
            self.curtain
        }
    }
}

/// How far each layer of a halo reaches, and its share of the halo's strength.
const HALO: [(i32, f32); 3] = [(12, 0.06), (7, 0.12), (3, 0.24)];

fn phase(progress: f32, from: f32, to: f32) -> f32 {
    ((progress - from) / (to - from)).clamp(0.0, 1.0)
}

fn faded(color: ThemeColor, share: f32) -> ThemeColor {
    blend(ThemeColor::TRANSPARENT, color, share)
}

fn rect(
    painter: &mut ScenePainter<'_>,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: ThemeColor,
) {
    if right > left && bottom > top && color.alpha() > 0 {
        painter.fill(Area::new(left, top, right - left, bottom - top), color);
    }
}

fn halo(painter: &mut ScenePainter<'_>, around: Area, color: ThemeColor, strength: f32) {
    for (reach, share) in HALO {
        rect(
            painter,
            around.x - reach,
            around.y - reach,
            around.right() + reach,
            around.bottom() + reach,
            faded(color, share * strength),
        );
    }
}

fn typed(line: &str, share: f32) -> String {
    let count = line.chars().count();
    let shown = ((count as f32 * share).ceil() as usize).min(count);
    line.chars().take(shown).collect()
}

/// Starts this thread's scenes afresh, as a new generation does.
#[cfg(test)]
pub(super) fn forget_session_scenes() {
    SCENES.with(|scenes| *scenes.borrow_mut() = SessionScenes::default());
}
