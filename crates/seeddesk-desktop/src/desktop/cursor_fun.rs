//! Desktop declarations for cursor sleep, dizzy, and comet effects; broker runs idle/wake clocks
//! locally. Disabled under high contrast, disabled effects/motion (`Ctrl+Alt+Shift+E`),
//! lock/credential prompts, client cursors, and desktop tools; dizzy triggers when shake growth
//! peaks and begins shrinking.
use super::typing_sparks::{SPARK_FIRE_COOL, SPARK_FIRE_HOT};
use super::*;
use seeddesk_core::desktop_protocol::{CursorComet, CursorDizzy, CursorSleep};
use std::time::{Duration, Instant};

/// How long falling asleep takes once the pointer has been left alone long
/// enough.
const FALL_MS: u32 = 4_000;
/// How strongly a sleeping swinging pointer is pulled into its hanging pose:
/// the designed gravity of the swing.
const SAG_GRAVITY: u32 = 1_500;
/// The colour of the "Zzz": a soft night blue, which the broker sets off
/// with a dark rim so it reads over light windows too.
const ZZZ_RGBA: [u8; 4] = [150, 180, 255, 255]; // theme-ratchet: content

fn playful(state: &DesktopState) -> bool {
    seeddesk_ui::appearance::screen_effects()
        && !seeddesk_ui::appearance::high_contrast()
        && !seeddesk_ui::appearance::reduced_motion()
        && !super::exclusive_or_auth(state)
}

fn joins_in(worn: PointerCursor) -> bool {
    !matches!(worn, PointerCursor::ClientSurface | PointerCursor::Hidden)
}

/// How the pointer wearing `worn`, drawn as `spans`, falls asleep, when the
/// person's choices let it: only pointers aimed by their tip tilt, exactly
/// the ones that swing; any other only breathes its "Zzz".
pub(super) fn sleeping_cursor(
    state: &DesktopState,
    worn: Option<PointerCursor>,
    spans: &[CursorSpan],
) -> Option<CursorSleep> {
    let worn = worn.filter(|worn| joins_in(*worn))?;
    let choice = seeddesk_ui::appearance::pointer_sleep();
    if !choice.enabled || !playful(state) {
        return None;
    }
    Some(CursorSleep {
        after_ms: choice.after_minutes.saturating_mul(60_000),
        fall_ms: FALL_MS,
        tilt_mrad: if super::cursor_swing::swings(worn) {
            hanging_tilt(spans)
        } else {
            0
        },
        sag_gravity: SAG_GRAVITY,
        zzz: true,
        zzz_rgba: ZZZ_RGBA,
    })
}

/// Clockwise angle (milliradians) around the hotspot until the cursor's center of mass hangs
/// straight down; stops there so the drooping tip doesn't swing past into a mirror pose.
fn hanging_tilt(spans: &[CursorSpan]) -> i32 {
    let [x, y] = super::cursor_swing::centre_of(spans);
    if x == 0 && y == 0 {
        return 0;
    }
    let turn = f64::from(x).atan2(f64::from(y)) * 1000.0;
    (turn.round() as i32).clamp(
        -seeddesk_core::desktop_protocol::MAX_CURSOR_SLEEP_TILT_MRAD,
        seeddesk_core::desktop_protocol::MAX_CURSOR_SLEEP_TILT_MRAD,
    )
}

const HARD_SHAKE_GROWTH: u32 = CURSOR_SIZE_STEPS * 3 / 4;
const DIZZY_MS: u32 = 2_500;
/// How many stars circle it, and their colour: a warm cartoon yellow, which
/// the broker sets off with a dark rim.
const DIZZY_STARS: u8 = 3;
const STAR_RGBA: [u8; 4] = [255, 214, 64, 255]; // theme-ratchet: content

/// What the desktop remembers of a shake: the largest the arrow grew in it,
/// and the dizzy spell it began.
///
/// Made of readings of the pointer clock, which no reload can hand across,
/// so it lives here rather than in [`DesktopState`]; a generation taking over
/// starts without a spell, as it starts measuring the shake afresh.
struct Dizziness {
    peak: u32,
    spell: Option<(u64, Instant)>,
    next_id: u64,
}

thread_local! {
    static DIZZINESS: RefCell<Dizziness> = RefCell::new(Dizziness {
        peak: 0,
        spell: None,
        // PID high bits keep spell IDs distinct from predecessor generations for the broker.
        next_id: u64::from(std::process::id()) << 32,
    });
}

/// The arrow's growth went from `previous` to `growth`: a hard shake whose
/// arrow begins to shrink back begins a dizzy spell.
pub(super) fn note_cursor_growth(previous: u32, growth: u32) {
    DIZZINESS.with(|dizziness| {
        let dizziness = &mut *dizziness.borrow_mut();
        if growth > previous {
            dizziness.peak = dizziness.peak.max(growth);
        } else if growth < previous && dizziness.peak >= HARD_SHAKE_GROWTH {
            dizziness.next_id = dizziness.next_id.wrapping_add(1);
            dizziness.spell = Some((dizziness.next_id, pointer_now()));
            dizziness.peak = 0;
        }
        if growth == 0 {
            dizziness.peak = 0;
        }
    });
}

#[cfg(test)]
pub(super) fn forget_dizziness() {
    DIZZINESS.with(|dizziness| {
        let dizziness = &mut *dizziness.borrow_mut();
        dizziness.peak = 0;
        dizziness.spell = None;
    });
}

pub(super) fn dizzy_cursor(
    state: &DesktopState,
    worn: Option<PointerCursor>,
) -> Option<CursorDizzy> {
    worn.filter(|worn| joins_in(*worn))?;
    if !seeddesk_ui::appearance::pointer_dizzy().enabled || !playful(state) {
        return None;
    }
    let (id, since) = DIZZINESS.with(|dizziness| dizziness.borrow().spell)?;
    let running =
        pointer_now().saturating_duration_since(since) < Duration::from_millis(u64::from(DIZZY_MS));
    running.then_some(CursorDizzy {
        id,
        duration_ms: DIZZY_MS,
        stars: DIZZY_STARS,
        star_rgba: STAR_RGBA,
    })
}

/// The comet's tail behind fast motion of the pointer wearing `worn`, when
/// the person's choices let it trail one: burning in the very fire the
/// sparks thrown from the caret burn in, so every spark looks alike.
pub(super) fn comet_cursor(
    state: &DesktopState,
    worn: Option<PointerCursor>,
) -> Option<CursorComet> {
    worn.filter(|worn| joins_in(*worn))?;
    let choice = seeddesk_ui::appearance::pointer_comet();
    if !choice.enabled || !playful(state) {
        return None;
    }
    Some(CursorComet {
        tail_ms: choice.length.tail_ms(),
        sparks: choice.sparks.per_hundred_pixels(),
        cool_fire: SPARK_FIRE_COOL,
        hot_fire: SPARK_FIRE_HOT,
    })
}
