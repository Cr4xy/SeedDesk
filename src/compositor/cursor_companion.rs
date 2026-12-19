//! The pointer's companion as the broker plays it.
//!
//! The generation declares whether the pointer has a companion, how large it
//! is and where on the current drawing it may sit ([`CursorCompanion`]); the
//! broker plays the creature on its own clock, from where the pointer really
//! is when each frame is drawn, so it keeps pace with every display's refresh
//! without a round trip. Its behaviour and drawing are the core crate's
//! ([`seeddesk_core::cursor_companion`]); this keeps the creature as it
//! stands and draws it into the pointer of every live path. Captures never
//! see it: they compose the pointer without it.
//!
//! It is drawn wherever it stands, not only on the display holding the
//! pointer: a display it runs across while the pointer is on another one
//! draws it alone, as that display's pointer, so it never vanishes as it
//! chases the pointer over the edge between them.
//!
//! A creature at rest — breathing, blinking, asleep — moves only at its calm
//! steps, so one timer wakes the display holding the pointer, and any
//! display it stands on, at each of them; a running, hopping or tumbling one
//! owes those displays a frame at every refresh, like a swinging pointer.

use crate::desktop_protocol::{CursorSpan, DesktopAppearance};
use crate::model::{Point, Rect};
use seeddesk_core::cursor_companion::behaviour::{CompanionMotion, Surroundings};
use seeddesk_core::cursor_companion::paint::CompanionPainter;
use seeddesk_core::scene::OutputGrid;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::sync::Arc;
use std::time::Instant;
use tracing::error;

/// How much of a press's nod the creature's landing gives a swinging
/// pointer: the arrow dips a few degrees under its weight.
const LANDING_NOD: f64 = 0.6;
/// Margin in logical pixels around a display edge for redrawing a nearby companion: exceeds its
/// full sprite/decorations bounds and max single-refresh travel distance.
const NEAR: f64 = 96.0;

#[derive(Debug, Default)]
pub(super) struct CursorCompanionPlayer {
    motion: CompanionMotion,
    painter: CompanionPainter,
}

impl CursorCompanionPlayer {
    /// Whether it is running, hopping or tumbling: the display holding the
    /// pointer owes the next frame.
    pub(super) fn moving(&self) -> bool {
        self.motion.moving()
    }

    /// Where its feet stand, in logical desktop pixels, for a test to
    /// report.
    #[cfg(test)]
    pub(super) fn feet(&self) -> Option<[f64; 2]> {
        self.motion.appearance().map(|seen| seen.at)
    }

    #[cfg(test)]
    pub(super) fn sitting(&self) -> bool {
        self.motion.sitting()
    }

    #[cfg(test)]
    pub(super) fn staggering(&self) -> bool {
        self.motion.appearance().is_some_and(|seen| {
            seen.decorations.iter().any(|decoration| {
                matches!(
                    decoration,
                    seeddesk_core::cursor_companion::behaviour::Decoration::Star(..)
                )
            })
        })
    }

    #[cfg(test)]
    pub(super) fn pouncing(&self) -> bool {
        self.motion.appearance().is_some_and(|seen| {
            seen.decorations.iter().any(|decoration| {
                matches!(
                    decoration,
                    seeddesk_core::cursor_companion::behaviour::Decoration::Spark(..)
                )
            })
        })
    }

    #[cfg(test)]
    pub(super) fn sleeping(&self) -> bool {
        self.motion.appearance().is_some_and(|seen| {
            seen.decorations.iter().any(|decoration| {
                matches!(
                    decoration,
                    seeddesk_core::cursor_companion::behaviour::Decoration::Sleep(..)
                )
            })
        })
    }

    pub(super) fn compose(
        &mut self,
        appearance: &DesktopAppearance,
        pointer: Point,
        grid: OutputGrid,
        cursor: &[CursorSpan],
    ) -> Option<Vec<CursorSpan>> {
        let companion = appearance.cursor_companion.as_ref()?;
        // A pointer hidden — a program hiding it, a film playing — hides its
        // companion too.
        if cursor.is_empty() || !grid.rectangle.contains(pointer) {
            return None;
        }
        let seen = self.motion.appearance()?;
        Some(
            self.painter
                .compose(&seen, pointer, grid, cursor, companion.size_percent),
        )
    }

    /// Draws only the companion beside `pointer` on its display, used when an app (e.g.
    /// Thunderbird, browsers, X11 apps) renders its own cursor surface.
    fn alone(
        &mut self,
        appearance: &DesktopAppearance,
        pointer: Point,
        grid: OutputGrid,
    ) -> Vec<CursorSpan> {
        let (Some(companion), Some(seen)) = (
            appearance.cursor_companion.as_ref(),
            self.motion.appearance(),
        ) else {
            return Vec::new();
        };
        if !grid.rectangle.contains(pointer) {
            return Vec::new();
        }
        self.painter
            .compose(&seen, pointer, grid, &[], companion.size_percent)
    }

    /// Draws the companion on an adjacent display when the pointer is elsewhere but the creature
    /// overlaps this display; returns the anchor point on this display nearest its feet.
    fn stray(
        &mut self,
        appearance: &DesktopAppearance,
        pointer: Point,
        grid: OutputGrid,
    ) -> Option<(Point, Vec<CursorSpan>)> {
        let companion = appearance.cursor_companion.as_ref()?;
        if appearance.cursor.is_empty() || grid.rectangle.contains(pointer) {
            return None;
        }
        let seen = self.motion.appearance()?;
        let display = grid.rectangle;
        let anchor = Point {
            x: seen.at[0].clamp(
                f64::from(display.x),
                f64::from(display.x) + f64::from(display.width - 1).max(0.0),
            ),
            y: seen.at[1].clamp(
                f64::from(display.y),
                f64::from(display.y) + f64::from(display.height - 1).max(0.0),
            ),
        };
        let spans = self
            .painter
            .compose(&seen, anchor, grid, &[], companion.size_percent);
        let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        let shows = spans.iter().any(|span| {
            let left = anchor.x + f64::from(span.dx) / unit;
            let top = anchor.y + f64::from(span.dy) / unit;
            let right = left + f64::from(span.width) / unit;
            let bottom = top + f64::from(span.height) / unit;
            left < f64::from(display.x) + f64::from(display.width)
                && right > f64::from(display.x)
                && top < f64::from(display.y) + f64::from(display.height)
                && bottom > f64::from(display.y)
        });
        shows.then_some((anchor, spans))
    }

    /// Whether the creature stands on `display` or near enough to it that
    /// its next step may carry it there or off it: a display it runs onto or
    /// away from is drawn again so it appears and leaves there too.
    pub(super) fn near(&self, appearance: &DesktopAppearance, display: Rect) -> bool {
        let (Some(companion), Some(seen)) = (
            appearance.cursor_companion.as_ref(),
            self.motion.appearance(),
        ) else {
            return false;
        };
        let reach = NEAR * f64::from(companion.size_percent) / 100.0;
        seen.at[0] > f64::from(display.x) - reach
            && seen.at[0] < f64::from(display.x) + f64::from(display.width) + reach
            && seen.at[1] > f64::from(display.y) - reach
            && seen.at[1] < f64::from(display.y) + f64::from(display.height) + reach
    }
}

pub(super) struct DisplayCursor {
    /// The point the drawing hangs from: the pointer's hotspot, or on a
    /// display the companion strayed onto, the point of it nearest the
    /// creature.
    pub(super) at: Point,
    /// The pointer as drawn, swung and with its companion; `None` when it
    /// stands exactly as declared.
    pub(super) live: Option<Arc<Vec<CursorSpan>>>,
    /// The companion alone, hung from the same point: what is drawn when a
    /// program's own cursor surface stands in for the pointer. Empty without
    /// a companion to draw.
    pub(super) companion: Arc<Vec<CursorSpan>>,
}

impl super::WaylandState {
    /// What the display `grid` draws as its pointer live: on the display
    /// holding the pointer at `pointer`, the pointer swung and with its
    /// companion, and the companion alone for when a program draws the
    /// pointer itself; on another display the companion alone while some of
    /// it stands there, so it is seen wherever it runs and whoever draws the
    /// pointer; otherwise the pointer as [`Self::live_cursor`] has it.
    ///
    /// Exclusive surfaces (lock screen, exclusive consent) pause the pointer's
    /// swing and companion; open cards and private fields leave them running.
    pub(super) fn display_cursor(&mut self, pointer: Point, grid: OutputGrid) -> DisplayCursor {
        if self.desktop_appearance.scene_plane == crate::desktop_protocol::ScenePlane::Exclusive {
            return DisplayCursor {
                at: pointer,
                live: None,
                companion: Arc::default(),
            };
        }
        if let Some((anchor, spans)) =
            self.cursor_companion
                .stray(&self.desktop_appearance, pointer, grid)
        {
            let spans = Arc::new(spans);
            return DisplayCursor {
                at: anchor,
                live: Some(Arc::clone(&spans)),
                companion: spans,
            };
        }
        let companion = if self.desktop_appearance.cursor_presentation
            == crate::desktop_protocol::CursorPresentation::ClientSurface
        {
            self.cursor_companion
                .alone(&self.desktop_appearance, pointer, grid)
        } else {
            Vec::new()
        };
        DisplayCursor {
            at: pointer,
            live: self.live_cursor(pointer, grid),
            companion: Arc::new(companion),
        }
    }

    pub(super) fn live_cursor(
        &mut self,
        pointer: Point,
        grid: OutputGrid,
    ) -> Option<Arc<Vec<CursorSpan>>> {
        let swung = self
            .cursor_swing
            .spans(&self.desktop_appearance, grid.scale_percent);
        let base = super::cursor_swing::shown(&self.desktop_appearance.cursor, swung.as_ref());
        match self
            .cursor_companion
            .compose(&self.desktop_appearance, pointer, grid, base)
        {
            Some(spans) => Some(Arc::new(spans)),
            None => swung,
        }
    }
}

impl super::Runtime {
    /// Plays the companion up to `at`, the moment the frame being drawn is
    /// shown. The session's switch for screen effects sends it away.
    pub(super) fn advance_cursor_companion(&mut self, at: Instant) {
        let pointer = self.model.pointer();
        let pointer_sleep = self.cursor_drowse(at).sleepiness;
        let bedside = (pointer_sleep > 0.0)
            .then(|| self.cursor_bedside())
            .flatten();
        let dizzy = self.cursor_dizziness(at) > 0.0;
        let sparks = self.cursor_comet_sparks(at);
        let wayland = &mut self.wayland;
        let Some(companion) = wayland.desktop_appearance.cursor_companion.filter(|_| {
            !self.effects_disabled
                && wayland.desktop_appearance.scene_plane
                    != crate::desktop_protocol::ScenePlane::Exclusive
        }) else {
            wayland.cursor_companion.motion.clear();
            return;
        };
        let display = wayland
            .desktop_outputs
            .iter()
            .copied()
            .find(|output| output.contains(pointer));
        let seat = companion.seat.map(|seat| {
            wayland
                .cursor_swing
                .point(&wayland.desktop_appearance, seat)
        });
        let around = Surroundings {
            pointer,
            seat,
            size: f64::from(companion.size_percent) / 100.0,
            display,
            pointer_sleep,
            bedside,
            dizzy,
            sparks: &sparks,
        };
        wayland.cursor_companion.motion.advance(&around, at);
        if wayland.cursor_companion.motion.take_landing() {
            self.kick_cursor_swing(|physics| f64::from(physics.press_spin) * LANDING_NOD);
        }
        self.arm_cursor_companion_steps();
    }

    /// The right and bottom of the pointer's drawing as it hangs once fast
    /// asleep, in logical pixels from the hotspot: where its companion lies
    /// down beside it. None when there is no drawing to lie beside.
    fn cursor_bedside(&self) -> Option<[f64; 2]> {
        let appearance = &self.wayland.desktop_appearance;
        let turn = appearance
            .cursor_sleep
            .map_or(0.0, |sleep| f64::from(sleep.tilt_mrad) / 1000.0);
        let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        appearance
            .cursor
            .iter()
            .filter(|span| span.rgba[3] >= 128)
            .flat_map(|span| {
                let (right, bottom) = (
                    span.dx.saturating_add(span.width),
                    span.dy.saturating_add(span.height),
                );
                [
                    [span.dx, span.dy],
                    [right, span.dy],
                    [span.dx, bottom],
                    [right, bottom],
                ]
            })
            .map(|corner| seeddesk_core::cursor_fun::tilted(corner, turn))
            .fold(None, |reach: Option<[f64; 2]>, [x, y]| {
                Some(reach.map_or([x, y], |[right, bottom]| [right.max(x), bottom.max(y)]))
            })
            .map(|[right, bottom]| [right / unit, bottom / unit])
    }

    fn damage_cursor_companion_step(&mut self) -> bool {
        if self.wayland.desktop_appearance.cursor_companion.is_none() || self.effects_disabled {
            return false;
        }
        let pointer = self.model.pointer();
        let wayland = &self.wayland;
        let owed: Vec<Rect> = wayland
            .desktop_outputs
            .iter()
            .copied()
            .filter(|output| {
                output.contains(pointer)
                    || wayland
                        .cursor_companion
                        .near(&wayland.desktop_appearance, *output)
            })
            .collect();
        self.damage_outputs(|output: Rect| owed.contains(&output));
        true
    }

    fn arm_cursor_companion_steps(&mut self) {
        if self.cursor_companion_steps_armed {
            return;
        }
        let Some(due) = self.wayland.cursor_companion.motion.next_calm_step() else {
            return;
        };
        let wait = until(due);
        let armed = self
            .loop_handle
            .insert_source(Timer::from_duration(wait), |_, _, runtime| {
                if runtime.damage_cursor_companion_step() {
                    runtime.draw_damaged_outputs();
                }
                let next = runtime
                    .wayland
                    .cursor_companion
                    .motion
                    .next_calm_step()
                    .filter(|_| {
                        runtime
                            .wayland
                            .desktop_appearance
                            .cursor_companion
                            .is_some()
                    });
                match next {
                    Some(due) => TimeoutAction::ToDuration(until(due)),
                    None => {
                        runtime.cursor_companion_steps_armed = false;
                        TimeoutAction::Drop
                    }
                }
            });
        match armed {
            Ok(_) => self.cursor_companion_steps_armed = true,
            Err(error) => error!(
                event = "cursor_companion_timer_failed",
                %error,
                "the pointer's companion stands still while the pointer rests"
            ),
        }
    }
}

/// How long until a calm step due at `due`. A step already past — the
/// display holding the pointer drew nothing since, so the creature's clock
/// stood still — is waited for a whole step from now rather than at once.
fn until(due: Instant) -> std::time::Duration {
    let now = crate::clock::behaviour();
    if due > now {
        due - now
    } else {
        std::time::Duration::from_secs_f64(
            1.0 / seeddesk_core::cursor_companion::behaviour::CALM_STEPS_PER_SECOND,
        )
    }
}
