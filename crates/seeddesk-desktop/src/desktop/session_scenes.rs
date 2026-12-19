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
//! A scene is drawn afresh at every frame it runs, from plain rectangles of
//! the theme's own colours alone. During a lock or shutdown animation the
//! display and capture compositions are drawn separately. Idle frames
//! share their base again.
//!
//! None of it is kept across a reload: a generation taking over finds no
//! scene running, and plays none for a resume or a lock it did not see.

use super::*;
use seeddesk_ui::appearance::motion::{blend, frame_micros};
use seeddesk_ui::appearance::skin::{self, Area, Painter};
use seeddesk_ui::appearance::theme::scenes::{Moment, Scene, SceneName};
use seeddesk_ui::appearance::theme::{Color as ThemeColor, FaceRole};

/// How long a resume waits for the screens to light before its scene is
/// given up: a screen that stays dark after waking is one nobody is
/// watching, and a scene played minutes later would mark nothing.
const RESUME_WAIT_MICROS: u64 = 2_000_000;

/// Hold duration for the ending scene's last frame after telling the broker to end the session; if
/// power-off is refused, the screen returns rather than staying dark.
const ENDED_HOLD_MICROS: u64 = 3_000_000;

#[derive(Clone, Copy, Debug)]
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
/// reduced motion or high contrast, or the theme names one this build does
/// not carry.
fn chosen(moment: Moment) -> Option<Scene> {
    if seeddesk_ui::appearance::reduced_motion() || seeddesk_ui::appearance::high_contrast() {
        return None;
    }
    shell_theme()
        .scenes
        .at(moment)
        .filter(|scene| scene.name != SceneName::Unknown)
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
        scenes.playing = scenes.playing.filter(|playing| {
            playing.moment == Moment::SessionEnd
                || now.saturating_sub(playing.since) < playing.scene.duration_micros()
        });
        if let Some((_, at)) = scenes.ended {
            if now.saturating_sub(at) >= ENDED_HOLD_MICROS {
                scenes.playing = scenes
                    .playing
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
        let running = scenes.playing.filter(|playing| {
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
        let playing = scenes.playing?;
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
        scenes.playing.map(|playing| {
            (
                playing,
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
    let palette = &theme.palette.shell;
    let inks = Inks {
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
    };
    for (index, output) in state.outputs.iter().copied().enumerate() {
        if state
            .displays
            .get(index)
            .is_some_and(|display| display.mirror_of.is_some())
        {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        let painter = &mut ScenePainter::solids(elements, grid).clipped_to(&state.outputs);
        let screen = area(output);
        let fade_back = playing.moment != Moment::SessionEnd;
        match playing.scene.name {
            SceneName::BootReadout => {
                let lines = readout_lines(state);
                boot_readout(painter, screen, progress, &inks);
                let font = ShellFont::of(FaceRole::Monospace, theme.typography.shell.body);
                for (text, top) in typed_lines(screen, progress, &lines, font.line_height) {
                    if top + font.line_height <= lifted_edge(screen, progress) {
                        push_text(
                            elements,
                            grid,
                            font,
                            &text,
                            screen.x + screen.width / 12,
                            top,
                            inks.focus.premultiplied(),
                        );
                    }
                }
            }
            SceneName::CrtCollapse => crt(painter, screen, progress, &inks, fade_back),
            SceneName::CrtWarmup => crt(painter, screen, 1.0 - progress, &inks, false),
            SceneName::BookOpen => book_open(painter, screen, progress, &inks),
            SceneName::BookClose => book_close(painter, screen, progress, &inks, fade_back),
            SceneName::CurtainsOpen => curtains_open(painter, screen, progress, &inks),
            SceneName::LightsDim => {
                lights(painter, screen, progress, &inks, Lights::Dim { fade_back })
            }
            SceneName::LightsUp => lights(painter, screen, progress, &inks, Lights::Up),
            SceneName::RoseBloom => rose_bloom(painter, screen, progress, &inks),
            SceneName::RoseVespers => rose_vespers(painter, screen, progress, &inks, fade_back),
            SceneName::Unknown => {}
        }
    }
}

/// The colours a scene is drawn in: the theme's curtain and its rules, its
/// panels and their outline, its words, the ring round the window holding
/// the keyboard and the warm face its controls light to.
struct Inks {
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

fn smooth(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}

fn ease_in(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    value * value * value
}

fn ease_out_back(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0) - 1.0;
    let overshoot = 1.6;
    1.0 + (overshoot + 1.0) * value * value * value + overshoot * value * value
}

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
    for (reach, share) in [(12, 0.06), (7, 0.12), (3, 0.24)] {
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

fn lifted_edge(screen: Area, progress: f32) -> i32 {
    let lift = smooth(phase(progress, 0.3, 1.0));
    screen.y + (screen.height as f32 * (1.0 - lift)).round() as i32
}

fn boot_readout(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks) {
    let edge = lifted_edge(screen, progress);
    if edge <= screen.y {
        return;
    }
    skin::curtain(
        painter,
        &shell_theme(),
        Area {
            height: edge - screen.y,
            ..screen
        },
        &curtain_look(),
    );
    let fading = 1.0 - phase(progress, 0.85, 1.0);
    let line = Area::new(screen.x, edge - 2, screen.width, 2);
    halo(painter, line, inks.focus, fading);
    rect(
        painter,
        line.x,
        line.y,
        line.right(),
        line.bottom(),
        faded(blend(inks.focus, inks.text, 0.5), fading),
    );
}

fn readout_lines(state: &DesktopState) -> Vec<String> {
    let screens = state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .count()
        .max(state.outputs.len().min(1));
    let windows = state.windows.iter().filter(|window| window.mapped).count();
    vec![
        "> SEEDDESK".to_owned(),
        format!("> {} ........ OK", ui_static("IDENTITY")),
        format!("> {} ........ {screens}", ui_static("SCREENS")),
        format!("> {} ........ {windows}", ui_static("WINDOWS")),
        format!("> {}_", ui_static("SYSTEMS ONLINE")),
    ]
}

fn typed_lines(
    screen: Area,
    progress: f32,
    lines: &[String],
    line_height: i32,
) -> Vec<(String, i32)> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let start = 0.02 + index as f32 * 0.07;
            let typed = phase(progress, start, start + 0.08);
            if typed <= 0.0 {
                return None;
            }
            let count = line.chars().count();
            let shown = ((count as f32 * typed).ceil() as usize).min(count);
            let text: String = line.chars().take(shown).collect();
            let top = screen.y + screen.height / 4 + index as i32 * line_height * 3 / 2;
            Some((text, top))
        })
        .collect()
}

/// CRT switch-off animation (or warm-up when run backwards); `fade_back` lifts the dark off what
/// stands beneath at the end.
fn crt(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks, fade_back: bool) {
    let dark = inks.curtain;
    let middle = screen.y + screen.height / 2;
    let centre = screen.x + screen.width / 2;
    let core = blend(inks.focus, inks.text, 0.5);
    if progress < 0.5 {
        let squeeze = smooth(phase(progress, 0.0, 0.5));
        let half = ((screen.height as f32 / 2.0) * (1.0 - squeeze))
            .round()
            .max(1.0) as i32;
        rect(
            painter,
            screen.x,
            screen.y,
            screen.right(),
            middle - half,
            dark,
        );
        rect(
            painter,
            screen.x,
            middle + half,
            screen.right(),
            screen.bottom(),
            dark,
        );
        rect(
            painter,
            screen.x,
            middle - half,
            screen.right(),
            middle + half,
            faded(inks.focus, 0.65 * squeeze),
        );
        return;
    }
    let cover = if fade_back {
        1.0 - smooth(phase(progress, 0.8, 1.0))
    } else {
        1.0
    };
    rect(
        painter,
        screen.x,
        screen.y,
        screen.right(),
        screen.bottom(),
        faded(dark, cover),
    );
    if progress < 0.8 {
        let draw = ease_in(phase(progress, 0.5, 0.8));
        let half = ((screen.width as f32 / 2.0) * (1.0 - draw))
            .round()
            .max(2.0) as i32;
        let line = Area::new(centre - half, middle - 1, half * 2, 2);
        halo(painter, line, inks.focus, 1.0);
        rect(painter, line.x, line.y, line.right(), line.bottom(), core);
        return;
    }
    let fading = 1.0 - phase(progress, 0.8, 1.0);
    let point = Area::new(centre - 2, middle - 2, 4, 4);
    halo(painter, point, inks.focus, fading);
    rect(
        painter,
        point.x,
        point.y,
        point.right(),
        point.bottom(),
        faded(core, fading),
    );
}

/// How far apart, in logical pixels, a page's rules stand.
const PAGE_RULE: i32 = 32;

fn page(
    painter: &mut ScenePainter<'_>,
    screen: Area,
    left: i32,
    right: i32,
    face: ThemeColor,
    rule: ThemeColor,
) {
    rect(painter, left, screen.y, right, screen.bottom(), face);
    let mut y = screen.y + PAGE_RULE;
    while y < screen.bottom() {
        rect(painter, left, y, right, y + 1, rule);
        y += PAGE_RULE;
    }
}

fn book_open(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks) {
    let turn = smooth(progress) * std::f32::consts::FRAC_PI_2;
    let reach = (screen.width as f32 / 2.0 * turn.cos()).round() as i32;
    if reach <= 0 {
        return;
    }
    let spine = screen.x + screen.width / 2;
    let face = blend(inks.curtain, inks.text, 0.2 * turn.sin());
    let shadow = (24.0 * turn.sin()).round() as i32;
    for (step, share) in [(3, 0.05), (2, 0.08), (1, 0.12)] {
        let reach_out = reach + shadow * step / 3;
        rect(
            painter,
            spine - reach_out,
            screen.y,
            spine + reach_out,
            screen.bottom(),
            faded(inks.text, share),
        );
    }
    page(
        painter,
        screen,
        spine - reach,
        spine + reach,
        face,
        inks.rule,
    );
    rect(
        painter,
        spine - 1,
        screen.y,
        spine + 1,
        screen.bottom(),
        faded(inks.text, 0.5 * (1.0 - progress)),
    );
}

fn book_close(
    painter: &mut ScenePainter<'_>,
    screen: Area,
    progress: f32,
    inks: &Inks,
    fade_back: bool,
) {
    let settle = smooth(phase(progress, 0.7, 1.0));
    let shown = if fade_back { 1.0 - settle } else { 1.0 };
    let width = (screen.width * 7 / 10).min(screen.height * 11 / 10).max(2);
    let height = (width * 65 / 100).min(screen.height);
    let spine = screen.x + screen.width / 2;
    let book = Area::new(
        spine - width / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    let half = width / 2;
    rect(
        painter,
        screen.x,
        screen.y,
        screen.right(),
        screen.bottom(),
        faded(inks.curtain, shown),
    );
    let turn = smooth(phase(progress, 0.0, 0.7)) * std::f32::consts::PI;
    let closed_slide = ((half / 2) as f32 * settle).round() as i32;
    if turn < std::f32::consts::PI || fade_back {
        let pages = Area { height, ..book };
        if turn < std::f32::consts::PI {
            page(
                painter,
                pages,
                book.x,
                spine,
                faded(inks.panel, shown),
                faded(inks.rule, shown),
            );
            rect(
                painter,
                spine,
                book.y,
                book.right(),
                book.bottom(),
                faded(blend(inks.panel, inks.text, 0.08), shown),
            );
        }
    }
    let reach = (half as f32 * turn.cos().abs()).round() as i32;
    if turn <= std::f32::consts::FRAC_PI_2 {
        let face = blend(inks.panel, inks.text, 0.25 * turn.sin());
        rect(
            painter,
            spine,
            book.y,
            spine + reach,
            book.bottom(),
            faded(face, shown),
        );
    } else {
        let cover = blend(inks.focus, inks.text, 0.25 * turn.sin());
        let left = spine - reach + closed_slide;
        let right = spine + closed_slide;
        rect(
            painter,
            left,
            book.y,
            right,
            book.bottom(),
            faded(cover, shown),
        );
        rect(
            painter,
            right - 3,
            book.y,
            right,
            book.bottom(),
            faded(blend(cover, inks.text, 0.4), shown),
        );
    }
    if !fade_back && settle > 0.0 {
        rect(
            painter,
            screen.x,
            screen.y,
            screen.right(),
            screen.bottom(),
            faded(inks.curtain, settle),
        );
    }
}

/// How wide, in logical pixels, one pleat of a drape is when drawn closed.
const PLEAT: i32 = 56;

fn curtains_open(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks) {
    let open = ease_out_back(phase(progress, 0.0, 0.85));
    let shown = 1.0 - smooth(phase(progress, 0.8, 1.0));
    let half = screen.width / 2;
    let reach = ((half as f32) * (1.0 - 0.86 * open)).round().max(0.0) as i32;
    let pleats = (half / PLEAT).max(3);
    let tones = [0.0, 0.1, 0.22, 0.08];
    for side in [0, 1] {
        let (from, to) = if side == 0 {
            (screen.x, screen.x + reach)
        } else {
            (screen.right() - reach, screen.right())
        };
        let width = to - from;
        if width <= 0 {
            continue;
        }
        for pleat in 0..pleats {
            for (fold, tone) in tones.iter().enumerate() {
                let strip = pleat * tones.len() as i32 + fold as i32;
                let count = pleats * tones.len() as i32;
                let left = from + width * strip / count;
                let right = from + width * (strip + 1) / count;
                rect(
                    painter,
                    left,
                    screen.y,
                    right,
                    screen.bottom(),
                    faded(blend(inks.edge, inks.text, *tone), shown),
                );
            }
        }
        rect(
            painter,
            from,
            screen.bottom() - 10,
            to,
            screen.bottom(),
            faded(blend(inks.edge, inks.text, 0.35), shown),
        );
    }
    let valance = screen.height / 14;
    let wood = blend(inks.panel, inks.text, 0.8);
    rect(
        painter,
        screen.x,
        screen.y,
        screen.right(),
        screen.y + valance,
        faded(wood, shown),
    );
    let scallop = (valance / 3).max(4);
    let mut x = screen.x;
    let mut index = 0;
    while x < screen.right() {
        let depth = if index % 2 == 0 { scallop } else { scallop / 2 };
        rect(
            painter,
            x,
            screen.y + valance,
            (x + scallop * 2).min(screen.right()),
            screen.y + valance + depth,
            faded(wood, shown),
        );
        x += scallop * 2;
        index += 1;
    }
}

#[derive(Clone, Copy)]
enum Lights {
    /// Down: warm light fading off the screen while the room dims, then —
    /// `fade_back` — settling on the lock screen, or going out entirely.
    Dim {
        fade_back: bool,
    },
    Up,
}

/// How many bands a lamp's light is laid in, from the top of the screen
/// down: enough that its fall reads as smooth light.
const LAMP_BANDS: i32 = 24;

fn lights(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks, way: Lights) {
    let (warmth, dark) = match way {
        Lights::Dim { fade_back } => (
            0.55 * (1.0 - smooth(progress)),
            if fade_back {
                0.4 * (std::f32::consts::PI * progress).sin()
            } else {
                smooth(progress)
            },
        ),
        Lights::Up => (
            0.5 * (std::f32::consts::PI * progress).sin(),
            1.0 - smooth(progress),
        ),
    };
    rect(
        painter,
        screen.x,
        screen.y,
        screen.right(),
        screen.bottom(),
        faded(inks.dark(), dark),
    );
    if warmth <= 0.0 {
        return;
    }
    for band in 0..LAMP_BANDS {
        let top = screen.y + screen.height * band / LAMP_BANDS;
        let bottom = screen.y + screen.height * (band + 1) / LAMP_BANDS;
        let fall = 1.0 - band as f32 / LAMP_BANDS as f32;
        rect(
            painter,
            screen.x,
            top,
            screen.right(),
            bottom,
            faded(inks.warm, warmth * fall * fall),
        );
    }
}

fn rose_petals(
    painter: &mut ScenePainter<'_>,
    centre: [i32; 2],
    radius: f32,
    spin: f32,
    petal_scale: f32,
    shown: f32,
    inks: &Inks,
) {
    let [cx, cy] = centre;
    if shown <= 0.0 || radius <= 2.0 {
        return;
    }
    let jewels = [
        inks.focus,
        inks.amethyst,
        inks.emerald,
        inks.ruby,
        inks.amber,
    ];
    let lead = inks.dark();
    let half = (radius * 0.17 * petal_scale).round().max(4.0) as i32;
    for index in 0..12 {
        let angle = index as f32 * (std::f32::consts::TAU / 12.0) + spin;
        let px = cx + (angle.cos() * radius).round() as i32;
        let py = cy + (angle.sin() * radius).round() as i32;
        let jewel = jewels[index % jewels.len()];
        let box_area = Area::new(px - half, py - half, half * 2, half * 2);
        halo(painter, box_area, jewel, 0.55 * shown);
        rect(
            painter,
            box_area.x - 2,
            box_area.y - 2,
            box_area.right() + 2,
            box_area.bottom() + 2,
            faded(lead, 0.85 * shown),
        );
        rect(
            painter,
            box_area.x,
            box_area.y,
            box_area.right(),
            box_area.bottom(),
            faded(jewel, 0.72 * shown),
        );
        let core = (half / 2).max(2);
        rect(
            painter,
            px - core,
            py - core,
            px + core,
            py + core,
            faded(blend(jewel, inks.text, 0.45), 0.78 * shown),
        );
    }
}

fn rose_bloom(painter: &mut ScenePainter<'_>, screen: Area, progress: f32, inks: &Inks) {
    let open = ease_out_back(phase(progress, 0.0, 0.78));
    let veil = 1.0 - smooth(phase(progress, 0.25, 0.92));
    let shown = 1.0 - smooth(phase(progress, 0.72, 1.0));
    let cx = screen.x + screen.width / 2;
    let cy = screen.y + screen.height / 2;
    let max_r = (screen.width.min(screen.height) as f32 * 0.48).max(24.0);
    if veil > 0.0 {
        rect(
            painter,
            screen.x,
            screen.y,
            screen.right(),
            screen.bottom(),
            faded(inks.curtain, 0.82 * veil),
        );
    }
    let split = ((screen.width as f32 * 0.52) * open).round() as i32;
    let mullion_w = 4;
    for mx in [cx - split - mullion_w, cx + split] {
        rect(
            painter,
            mx,
            screen.y,
            mx + mullion_w,
            screen.bottom(),
            faded(inks.dark(), 0.75 * shown),
        );
        rect(
            painter,
            mx + 1,
            screen.y,
            mx + mullion_w - 1,
            screen.bottom(),
            faded(inks.amber, 0.52 * shown),
        );
    }
    let outer_r = max_r * (0.28 + 0.82 * open);
    let inner_r = outer_r * 0.48;
    let spin = progress * std::f32::consts::FRAC_PI_6;
    rose_petals(painter, [cx, cy], outer_r, spin, 1.0, shown, inks);
    rose_petals(
        painter,
        [cx, cy],
        inner_r,
        -spin + std::f32::consts::FRAC_PI_6,
        0.75,
        shown * 0.9,
        inks,
    );
    let boss = ((max_r * 0.10) * (1.0 - 0.35 * progress)).round().max(4.0) as i32;
    let boss_area = Area::new(cx - boss, cy - boss, boss * 2, boss * 2);
    halo(painter, boss_area, inks.amber, 0.9 * shown);
    rect(
        painter,
        boss_area.x,
        boss_area.y,
        boss_area.right(),
        boss_area.bottom(),
        faded(blend(inks.amber, inks.text, 0.35), 0.88 * shown),
    );
}

fn rose_vespers(
    painter: &mut ScenePainter<'_>,
    screen: Area,
    progress: f32,
    inks: &Inks,
    fade_back: bool,
) {
    let gather = smooth(phase(progress, 0.0, 0.72));
    let settle = smooth(phase(progress, 0.68, 1.0));
    let shown = if fade_back { 1.0 - settle } else { 1.0 };
    let cx = screen.x + screen.width / 2;
    let cy = screen.y + screen.height / 2;
    let max_r = (screen.width.min(screen.height) as f32 * 0.50).max(24.0);
    let dusk = if fade_back {
        0.45 * (std::f32::consts::PI * progress).sin()
    } else {
        0.35 + 0.65 * settle
    };
    rect(
        painter,
        screen.x,
        screen.y,
        screen.right(),
        screen.bottom(),
        faded(inks.curtain, dusk),
    );
    let outer_r = max_r * (1.18 - 0.72 * gather);
    let inner_r = max_r * (0.70 - 0.46 * gather);
    let spin = (1.0 - gather) * std::f32::consts::FRAC_PI_4;
    let petal_alpha = shown * (1.0 - 0.65 * settle);
    rose_petals(painter, [cx, cy], outer_r, spin, 1.0, petal_alpha, inks);
    rose_petals(painter, [cx, cy], inner_r, -spin, 0.72, petal_alpha, inks);
    let bar = 2;
    rect(
        painter,
        cx - bar,
        screen.y,
        cx + bar,
        screen.bottom(),
        faded(inks.amber, 0.28 * petal_alpha),
    );
    rect(
        painter,
        screen.x,
        cy - bar,
        screen.right(),
        cy + bar,
        faded(inks.amber, 0.28 * petal_alpha),
    );
    let boss = ((max_r * 0.08) * (0.5 + 0.5 * gather)).round().max(4.0) as i32;
    let boss_area = Area::new(cx - boss, cy - boss, boss * 2, boss * 2);
    halo(painter, boss_area, inks.amber, 0.85 * petal_alpha);
    rect(
        painter,
        boss_area.x,
        boss_area.y,
        boss_area.right(),
        boss_area.bottom(),
        faded(inks.amber, 0.85 * petal_alpha),
    );
}

/// Starts this thread's scenes afresh, as a new generation does.
#[cfg(test)]
pub(super) fn forget_session_scenes() {
    SCENES.with(|scenes| *scenes.borrow_mut() = SessionScenes::default());
}
