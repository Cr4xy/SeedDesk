//! Separates binary device settings (`Switch`, handled uniformly) from live physical device state
//! (`Practice`) so changes can be felt directly.

use crate::localization::text as t;
use seeddesk_app_drawing::widget_source;
use std::collections::VecDeque;

use crate::mouse::service::{Acceleration, Settings};
use crate::mouse::widget::WidgetSource;

pub const SWITCH_DEFINITION: WidgetSource = widget_source!(Definition);
pub const WHEEL_DEFINITION: WidgetSource = widget_source!(Definition);

/// The wheel scroll amounts offered, in percent of the desktop's own. One more answer after them
/// withdraws the choice and goes back to the default.
pub const WHEEL_PERCENTS: [u16; 5] = [25, 50, 100, 200, 400];
pub const WHEEL_ANSWERS: usize = WHEEL_PERCENTS.len() + 1;

/// What one wheel answer reads on its button.
#[must_use]
pub fn wheel_answer(answer: usize) -> String {
    WHEEL_PERCENTS
        .get(answer)
        .map_or_else(|| t("Default").to_owned(), |percent| format!("{percent}%"))
}

/// What one wheel answer is called where it is read without its card.
#[must_use]
pub fn wheel_label(answer: usize) -> String {
    WHEEL_PERCENTS.get(answer).map_or_else(
        || t("Use default wheel amount").to_owned(),
        |percent| {
            crate::localization::message(
                "Wheel amount: {percent}%",
                &[("percent", &percent.to_string())],
            )
        },
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Switch {
    Acceleration,
    PrimaryButton,
    ScrollDirection,
    Tap,
    /// Whether a touchpad keeps working while the keyboard is being typed on.
    WhileTyping,
}

struct SwitchSpec {
    title: &'static str,
    explanation: &'static str,
    answers: [&'static str; 2],
    saved: [&'static str; 2],
    unavailable: &'static str,
}

macro_rules! switch_specs {
    ($self:expr, $($variant:ident => ($title:literal, $explanation:literal, $answers:expr);)*) => {
        match $self {
            $(Self::$variant => &SwitchSpec {
                title: $title,
                explanation: $explanation,
                answers: $answers,
                saved: [
                    concat!("switch-saved-", stringify!($variant), "-0"),
                    concat!("switch-saved-", stringify!($variant), "-1"),
                ],
                unavailable: concat!("switch-unavailable-", stringify!($variant)),
            },)*
        }
    };
}

fn switch_label(setting: &str, answers: [&str; 2], answer: usize) -> String {
    crate::localization::message(
        "switch-value",
        &[
            ("setting", setting),
            ("answer", answers.get(answer).copied().unwrap_or("?")),
        ],
    )
}

impl Switch {
    /// Acceleration is asked separately, beside the speed it scales. These are
    /// the rest, in the order the window puts them in.
    pub const ROWS: [Self; 4] = [
        Self::PrimaryButton,
        Self::ScrollDirection,
        Self::Tap,
        Self::WhileTyping,
    ];

    pub const ALL: [Self; 5] = [
        Self::Acceleration,
        Self::PrimaryButton,
        Self::ScrollDirection,
        Self::Tap,
        Self::WhileTyping,
    ];

    const fn spec(self) -> &'static SwitchSpec {
        switch_specs! {
            self,
            Acceleration => ("Pointer acceleration", "Quick movements go further.", ["Off", "On"]);
            PrimaryButton => ("Primary button", "Which button presses things.", ["Left", "Right"]);
            ScrollDirection => ("Scroll direction", "Which way the view moves.", ["Standard", "Natural"]);
            Tap => ("Tap to click", "Touch and lift, without pressing down.", ["Off", "On"]);
            WhileTyping => ("Touchpad while typing", "Ignore a palm resting while typing.", ["Stays on", "Pauses"]);
        }
    }

    /// What this switch is called. It is also the first half of every label
    /// this switch reports, so it is a name rather than a sentence.
    #[must_use]
    pub fn title(self) -> &'static str {
        t(self.spec().title)
    }

    #[must_use]
    pub fn explanation(self) -> &'static str {
        t(self.spec().explanation)
    }

    #[must_use]
    pub fn answers(self) -> [&'static str; 2] {
        self.spec().answers.map(t)
    }

    #[must_use]
    pub fn reading(self, settings: &Settings) -> Option<usize> {
        match self {
            Self::Acceleration => settings
                .acceleration
                .map(|profile| usize::from(profile == Acceleration::Adaptive)),
            Self::PrimaryButton => settings.left_handed.map(usize::from),
            Self::ScrollDirection => settings.natural_scroll.map(usize::from),
            Self::Tap => settings.tap.map(usize::from),
            Self::WhileTyping => settings.disable_while_typing.map(usize::from),
        }
    }

    pub fn write(self, settings: &mut Settings, answer: usize) {
        let chosen = answer != 0;
        match self {
            Self::Acceleration => {
                settings.acceleration = Some(if chosen {
                    Acceleration::Adaptive
                } else {
                    Acceleration::Flat
                });
            }
            Self::PrimaryButton => settings.left_handed = Some(chosen),
            Self::ScrollDirection => settings.natural_scroll = Some(chosen),
            Self::Tap => settings.tap = Some(chosen),
            Self::WhileTyping => settings.disable_while_typing = Some(chosen),
        }
    }

    /// Formats both switch title and answer for any answer (active or not) so reported labels
    /// uniquely name a setting.
    #[must_use]
    pub fn label(self, answer: usize) -> String {
        switch_label(self.title(), self.answers(), answer)
    }

    /// What is said in place of the two answers by a device that does not
    /// offer this switch at all.
    #[must_use]
    pub fn saved_message(self, answer: usize) -> seeddesk_app_services::regional::OwnedMessage {
        crate::localization::owned(self.spec().saved[usize::from(answer != 0)], &[])
    }

    pub fn unavailable_message(self) -> seeddesk_app_services::regional::OwnedMessage {
        crate::localization::owned(self.spec().unavailable, &[])
    }

    #[cfg(test)]
    pub fn unavailable(self) -> String {
        crate::localization::message("switch-unavailable", &[("setting", self.title())])
    }
}

pub const TOUCHPAD_DEFINITION: WidgetSource = widget_source!(Definition);

/// Drawn like a `Switch`, but carried out as a desktop intent via `App::set_enabled` rather than
/// `Settings` (only shown for touchpads that offer it).
pub struct Touchpad;

impl Touchpad {
    #[must_use]
    pub fn title() -> &'static str {
        t("Touchpad")
    }

    #[must_use]
    pub fn answers() -> [&'static str; 2] {
        [t("Off"), t("On")]
    }

    #[must_use]
    pub fn answer_of(enabled: bool) -> usize {
        usize::from(enabled)
    }

    #[must_use]
    pub const fn enabled_by(answer: usize) -> bool {
        answer != 0
    }

    #[must_use]
    pub fn label(answer: usize) -> String {
        switch_label(Self::title(), Self::answers(), answer)
    }
}

/// How many notches the speed scale has. Libinput's own scale runs from the
/// slowest at -1 through its neutral middle at 0 to the fastest at 1, so an
/// even number of notches always has a notch exactly on that middle.
pub const NOTCHES: i32 = crate::mouse::theme::SPEED_NOTCHES;

/// Snaps device readings to the nearest notch so slight driver/device float drift does not shift
/// the selected notch.
#[must_use]
pub fn notch_of(speed: f64) -> i32 {
    if !speed.is_finite() {
        return NOTCHES / 2;
    }
    let position = (speed.clamp(-1.0, 1.0) + 1.0) / 2.0 * f64::from(NOTCHES);
    #[allow(clippy::cast_possible_truncation)]
    let notch = position.round() as i32;
    notch.clamp(0, NOTCHES)
}

#[must_use]
pub fn speed_of(notch: i32) -> f64 {
    let notch = notch.clamp(0, NOTCHES);
    (f64::from(notch) / f64::from(NOTCHES)).mul_add(2.0, -1.0)
}

/// Minimum settable speed (5%): slower pointers cannot practically reach the UI control to undo it.
/// Enforced in the model so drag, step buttons, and arrow keys all stop at the same floor.
pub const SLOWEST_PERCENT: i32 = 5;

pub const SLOWEST_NOTCH: i32 = slowest_notch();

const fn slowest_notch() -> i32 {
    let mut notch = 0;
    while notch * 100 < SLOWEST_PERCENT * NOTCHES {
        notch += 1;
    }
    notch
}

/// Normalized share across the device's full range (including below `SLOWEST_NOTCH`), used to scale
/// the acceleration graph when a device is already slower than the UI floor.
#[must_use]
pub fn share_of(notch: i32) -> f64 {
    f64::from(notch.clamp(0, NOTCHES)) / f64::from(NOTCHES)
}

#[must_use]
pub fn settable(notch: i32) -> i32 {
    notch.clamp(SLOWEST_NOTCH, NOTCHES)
}

/// Steps along the scale clamped to the settable range, returning `None` at the ends or if clamping
/// would reverse direction (so stepping slower from below `SLOWEST_NOTCH` never speeds the pointer
/// up).
#[must_use]
pub fn stepped(from: i32, notches: i32) -> Option<i32> {
    let landing = settable(from.saturating_add(notches));
    (landing != from && (landing > from) == (notches > 0)).then_some(landing)
}

#[cfg(test)]
#[must_use]
pub fn speed_reading(notch: i32) -> String {
    crate::localization::message(
        "pointer-speed-value",
        &[(
            "percent",
            &(notch.clamp(0, NOTCHES) * 100 / NOTCHES).to_string(),
        )],
    )
}

pub const TRAIL_LIMIT: usize = 128;
pub const TRAIL_MILLISECONDS: u32 = 1_600;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trace {
    pub x: f64,
    pub y: f64,
    pub at: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Wheel {
    pub upwards: bool,
    pub notches: u32,
}

/// Logical button names as seen by the session (after primary-button swap), rather than physical
/// left/right positions.
pub const BUTTON_NAMES: [&str; 3] = ["Primary", "Middle", "Secondary"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Practice {
    pub trail: VecDeque<Trace>,
    pub buttons: [bool; 3],
    pub wheel: Option<Wheel>,
    /// The quickest the pointer has been seen moving inside the pad, in
    /// logical pixels a second, since it last came in.
    pub peak: f64,
    pub inside: bool,
}

impl Practice {
    pub fn moved(&mut self, x: f64, y: f64, at: u32) -> bool {
        let next = Trace { x, y, at };
        if let Some(previous) = self.trail.back().copied() {
            // A compositor timestamp is a wrapping millisecond counter, so an
            // elapsed time is only believable when it is small and forwards.
            let elapsed = at.wrapping_sub(previous.at);
            let travelled = (x - previous.x).hypot(y - previous.y);
            if (1..=500).contains(&elapsed) && travelled > 0.0 {
                self.peak = self
                    .peak
                    .max(travelled * 1000.0 / f64::from(elapsed))
                    .min(100_000.0);
            }
        }
        self.trail.push_back(next);
        while self.trail.len() > TRAIL_LIMIT {
            self.trail.pop_front();
        }
        self.trail
            .retain(|trace| at.wrapping_sub(trace.at) <= TRAIL_MILLISECONDS);
        self.inside = true;
        true
    }

    /// The pointer went somewhere else. The trail stays exactly as it was, so
    /// the movement somebody just made is still there to look at.
    pub fn left(&mut self) -> bool {
        let changed = self.inside;
        self.inside = false;
        changed
    }

    /// Tracks physical button state across the whole window (not just inside the pad) so pressing
    /// any control proves a primary-button swap reached the session.
    pub fn button(&mut self, which: usize, down: bool) -> bool {
        match self.buttons.get_mut(which) {
            Some(state) if *state != down => {
                *state = down;
                true
            }
            _ => false,
        }
    }

    pub fn scrolled(&mut self, upwards: bool) -> bool {
        self.wheel = Some(match self.wheel {
            Some(Wheel {
                upwards: before,
                notches,
            }) if before == upwards => Wheel {
                upwards,
                notches: notches.saturating_add(1).min(999),
            },
            _ => Wheel {
                upwards,
                notches: 1,
            },
        });
        true
    }

    pub fn clear(&mut self) {
        let inside = self.inside;
        *self = Self::default();
        self.inside = inside;
    }

    /// A new practice attempt clears readings while the hand keeps its buttons held.
    pub fn restart(&mut self) {
        let buttons = self.buttons;
        self.clear();
        self.buttons = buttons;
    }

    #[must_use]
    pub fn age(&self, trace: Trace) -> f64 {
        let newest = self.trail.back().map_or(trace.at, |last| last.at);
        let elapsed = newest.wrapping_sub(trace.at).min(TRAIL_MILLISECONDS);
        f64::from(elapsed) / f64::from(TRAIL_MILLISECONDS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_switch_reads_back_exactly_what_it_wrote() {
        for switch in Switch::ALL {
            for answer in 0..2 {
                let mut settings = Settings::default();
                switch.write(&mut settings, answer);
                assert_eq!(switch.reading(&settings), Some(answer), "{switch:?}");
                let mut expected = Settings::default();
                switch.write(&mut expected, answer);
                assert_eq!(settings, expected);
            }
        }
    }

    #[test]
    fn a_switch_a_device_says_nothing_about_reads_as_nothing() {
        for switch in Switch::ALL {
            assert_eq!(switch.reading(&Settings::default()), None, "{switch:?}");
            assert!(switch.unavailable().starts_with(switch.title()));
        }
    }

    #[test]
    fn a_label_names_its_switch_as_well_as_its_answer() {
        assert_eq!(
            Switch::PrimaryButton.label(0),
            "Primary button: Left",
            "the whole label is what a report is looked up by"
        );
        assert_eq!(Switch::Acceleration.label(1), "Pointer acceleration: On");
        for switch in Switch::ALL {
            for answer in 0..2 {
                assert!(switch.label(answer).starts_with(switch.title()));
            }
        }
    }

    #[test]
    fn the_scales_middle_notch_is_the_speed_a_device_starts_on() {
        assert_eq!(notch_of(0.0), NOTCHES / 2);
        assert!(speed_of(NOTCHES / 2).abs() < f64::EPSILON);
        assert_eq!(speed_reading(NOTCHES / 2), "Pointer speed: 50%");
        assert_eq!(notch_of(-1.0), 0);
        assert_eq!(speed_reading(0), "Pointer speed: 0%");
        assert_eq!(notch_of(1.0), NOTCHES);
        assert_eq!(speed_reading(NOTCHES), "Pointer speed: 100%");
    }

    #[test]
    fn every_notch_survives_a_trip_through_the_speed_it_stands_for() {
        for notch in 0..=NOTCHES {
            assert_eq!(notch_of(speed_of(notch)), notch);
            assert!((-1.0..=1.0).contains(&speed_of(notch)));
        }
    }

    #[test]
    fn the_scale_stops_above_a_pointer_that_could_not_be_driven_back() {
        const {
            assert!(SLOWEST_NOTCH > 0, "a scale that reached nothing would stop");
            assert!(SLOWEST_NOTCH * 100 / NOTCHES >= SLOWEST_PERCENT);
            assert!((SLOWEST_NOTCH - 1) * 100 / NOTCHES < SLOWEST_PERCENT);
        }
        assert_eq!(speed_reading(SLOWEST_NOTCH), "Pointer speed: 5%");
        for aimed in [i32::MIN, -NOTCHES, -1, 0, SLOWEST_NOTCH - 1] {
            assert_eq!(settable(aimed), SLOWEST_NOTCH, "{aimed}");
        }
        assert_eq!(settable(i32::MAX), NOTCHES);
        for notch in SLOWEST_NOTCH..=NOTCHES {
            assert_eq!(settable(notch), notch);
        }
    }

    #[test]
    fn a_step_moves_the_way_it_was_asked_to_or_says_it_cannot() {
        assert_eq!(stepped(NOTCHES / 2, 1), Some(NOTCHES / 2 + 1));
        assert_eq!(stepped(NOTCHES / 2, -1), Some(NOTCHES / 2 - 1));
        assert_eq!(stepped(NOTCHES, 1), None, "the fast end");
        assert_eq!(stepped(SLOWEST_NOTCH, -1), None, "the slow end");
        // A device an older session left below the scale can only be sped up,
        // and asking for slower must never be what speeds it up.
        for below in 0..SLOWEST_NOTCH {
            assert_eq!(stepped(below, -1), None, "{below}");
            assert_eq!(stepped(below, 1), Some(SLOWEST_NOTCH), "{below}");
        }
    }

    #[test]
    fn a_speed_a_device_answers_a_hair_away_from_still_reads_as_its_notch() {
        for notch in 0..=NOTCHES {
            for drift in [-1e-9, 0.0, 1e-9, 0.004, -0.004] {
                assert_eq!(notch_of(speed_of(notch) + drift), notch, "{notch} {drift}");
            }
        }
        for speed in [f64::NAN, f64::INFINITY, -12.0, 12.0] {
            assert!((0..=NOTCHES).contains(&notch_of(speed)));
        }
    }

    #[test]
    fn the_trail_keeps_only_what_was_just_drawn() {
        let mut practice = Practice::default();
        for step in 0..(TRAIL_LIMIT as u32 + 40) {
            practice.moved(f64::from(step), 0.0, step * 4);
        }
        assert!(practice.trail.len() <= TRAIL_LIMIT);
        let newest = practice.trail.back().copied().expect("a trail");
        assert!(practice
            .trail
            .iter()
            .all(|trace| newest.at.wrapping_sub(trace.at) <= TRAIL_MILLISECONDS));
        assert!((practice.age(newest) - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_quickest_movement_seen_is_measured_from_the_compositors_own_clock() {
        let mut practice = Practice::default();
        practice.moved(0.0, 0.0, 1_000);
        practice.moved(30.0, 40.0, 1_100);
        assert!((practice.peak - 500.0).abs() < 1e-6);
        practice.moved(31.0, 40.0, 1_600);
        assert!((practice.peak - 500.0).abs() < 1e-6);
    }

    #[test]
    fn an_impossible_gap_in_the_clock_measures_nothing_at_all() {
        let mut practice = Practice::default();
        practice.moved(0.0, 0.0, 10);
        practice.moved(400.0, 0.0, 9);
        practice.moved(800.0, 0.0, 9);
        assert!(
            (practice.peak - 0.0).abs() < f64::EPSILON,
            "400 pixels in no time at all is not a speed"
        );
        // Positions the newest wrapping timestamp cannot date are dropped rather than treated as
        // fresh; valid ones remain in the trail.
        assert_eq!(practice.trail.len(), 2);
        assert!((practice.trail.back().expect("a trail").x - 800.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_wheel_counts_one_way_and_starts_again_on_the_other() {
        let mut practice = Practice::default();
        practice.scrolled(true);
        practice.scrolled(true);
        assert_eq!(
            practice.wheel,
            Some(Wheel {
                upwards: true,
                notches: 2
            })
        );
        practice.scrolled(false);
        assert_eq!(
            practice.wheel,
            Some(Wheel {
                upwards: false,
                notches: 1
            })
        );
    }

    #[test]
    fn a_button_is_remembered_only_while_it_is_really_held() {
        let mut practice = Practice::default();
        assert!(practice.button(0, true));
        assert!(!practice.button(0, true), "and a repeat is not a change");
        assert_eq!(practice.buttons, [true, false, false]);
        assert!(practice.button(0, false));
        assert!(!practice.button(9, true), "a button there is no lamp for");
    }

    #[test]
    fn starting_again_forgets_the_movement_but_not_where_the_pointer_is() {
        let mut practice = Practice::default();
        practice.moved(4.0, 4.0, 10);
        practice.button(1, true);
        practice.scrolled(true);
        practice.clear();
        assert!(practice.trail.is_empty());
        assert_eq!(practice.buttons, [false; 3]);
        assert_eq!(practice.wheel, None);
        assert!(practice.inside, "the pointer did not go anywhere");
    }
}
