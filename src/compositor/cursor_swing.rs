//! The swinging pointer as the broker plays it.
//!
//! The generation declares whether and how the cursor swings
//! ([`CursorSwing`]); the broker swings it on its own clock, from where the
//! pointer really is when each frame is drawn, so the swing keeps pace with
//! every display's refresh without a round trip. The physics and the drawing
//! are the core crate's ([`seeddesk_core::cursor_swing`]); this keeps the
//! chain as it stands and the drawing it was last drawn in.
use crate::desktop_protocol::{
    CursorSpan, CursorSwing, CursorSwingLink, CursorSwingPhysics, DesktopAppearance,
    SCENE_UNITS_PER_PIXEL,
};
use crate::model::{Point, Rect};
use seeddesk_core::cursor_swing::{swung_point, swung_spans, SwingMotion, SWING_TURN_STEPS};
use std::sync::Arc;
use std::time::Instant;

/// How far asleep the pointer is as a frame shows it
/// ([`seeddesk_core::cursor_fun::PointerSleep`]), which is how far a pointer
/// tilts towards hanging from its tip.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Drowse {
    /// From 0 awake to 1 fast asleep.
    pub(super) sleepiness: f64,
    /// Target hang angle (`lean`, clockwise radians) and gravity strength (`sag`, logical px/s^2);
    /// both grow during sleep and zero immediately on wake so the spring snaps upright.
    pub(super) lean: f64,
    pub(super) sag: f64,
    /// How far a pointer that does not swing stands tilted over as one piece,
    /// in radians clockwise: the same pose, straightening a moment after it
    /// wakes.
    pub(super) tilt: f64,
}

/// The whole of `spans` turned as one piece about the hotspot: how a
/// pointer that does not swing is drawn tilted.
fn one_piece(spans: usize) -> CursorSwing {
    CursorSwing {
        links: vec![CursorSwingLink::new(
            u32::try_from(spans).unwrap_or(u32::MAX),
            [0, 0],
        )],
        // Only the drawing is wanted of it, which turns about the joint.
        end: [0, SCENE_UNITS_PER_PIXEL],
        physics: CursorSwingPhysics {
            mass_permille: 1000,
            stiffness: 0,
            drag_permille: 0,
            gravity: 0,
            press_spin: 0,
            wheel_spin: 0,
            bounce: false,
            joint_friction_permille: 0,
            time_scale_permille: 1_000,
            length_scale_permille: 1_000,
        },
    }
}

#[derive(Debug, Default)]
pub(super) struct CursorSwingPlayer {
    motion: SwingMotion,
    /// How far a pointer that does not swing stands tilted, in
    /// [`SWING_TURN_STEPS`] of a whole turn.
    tilt: i32,
    /// The render scale and turns the drawing below was drawn for. A display
    /// asking again for the same pose on the same grid redraws nothing.
    drawn: Option<(u32, Vec<i32>, Arc<Vec<CursorSpan>>)>,
}

impl CursorSwingPlayer {
    /// Forgets the drawing because the declaration it was drawn from changed,
    /// keeping the chain's pose: a new cursor shape swings on from where the
    /// old one stood.
    pub(super) fn declaration_changed(&mut self) {
        self.drawn = None;
    }

    /// Advances swing physics to `at` at `pointer` with `drowse`. Non-swinging cursors only track
    /// sleep tilt; disabling effects resets the chain upright.
    pub(super) fn advance(
        &mut self,
        appearance: &DesktopAppearance,
        enabled: bool,
        pointer: Point,
        at: Instant,
        displays: &[Rect],
        drowse: Drowse,
    ) {
        let tilt = match appearance.cursor_swing.as_ref().filter(|_| enabled) {
            Some(swing) => {
                self.motion.lean(drowse.lean, drowse.sag);
                self.motion.advance(swing, pointer, at, displays);
                0
            }
            None => {
                if self.motion.moving() || !self.motion.turns().is_empty() {
                    self.drawn = None;
                }
                self.motion.clear();
                if enabled {
                    (drowse.tilt / std::f64::consts::TAU * f64::from(SWING_TURN_STEPS)).round()
                        as i32
                        % SWING_TURN_STEPS
                } else {
                    0
                }
            }
        };
        if tilt != self.tilt {
            self.tilt = tilt;
            self.drawn = None;
        }
    }

    #[cfg(test)]
    pub(super) fn turns(&self) -> Vec<i32> {
        self.motion.turns()
    }

    /// Whether the chain still swings: the display holding the pointer owes
    /// the next frame.
    pub(super) fn moving(&self) -> bool {
        self.motion.moving()
    }

    /// Gives the chain a turn: `per_unit_mass` thousandths of a radian per
    /// second for a chain of unit weight, positive clockwise.
    pub(super) fn spin(&mut self, appearance: &DesktopAppearance, per_unit_mass: f64) {
        if appearance.cursor_swing.is_some() {
            self.motion.spin(per_unit_mass / 1000.0);
        }
    }

    /// Maps `point` (declared scene units from hotspot) to its current swung or sleep-tilted
    /// position in logical pixels from the hotspot.
    pub(super) fn point(&self, appearance: &DesktopAppearance, point: [i32; 2]) -> [f64; 2] {
        match appearance.cursor_swing.as_ref() {
            Some(swing) => swung_point(&appearance.cursor, swing, &self.motion.turns(), point),
            None if self.tilt != 0 => swung_point(
                &appearance.cursor,
                &one_piece(appearance.cursor.len()),
                &[self.tilt],
                point,
            ),
            None => {
                let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
                [f64::from(point[0]) / unit, f64::from(point[1]) / unit]
            }
        }
    }

    /// The cursor as the chain stands, drawn on a display rendering at
    /// `scale_percent`, or `None` when it stands as declared.
    pub(super) fn spans(
        &mut self,
        appearance: &DesktopAppearance,
        scale_percent: u32,
    ) -> Option<Arc<Vec<CursorSpan>>> {
        let tilted;
        let (swing, turns) = match appearance.cursor_swing.as_ref() {
            Some(swing) => (swing, self.motion.turns()),
            None if self.tilt != 0 => {
                tilted = one_piece(appearance.cursor.len());
                (&tilted, vec![self.tilt])
            }
            None => return None,
        };
        if let Some((scale, drawn_turns, spans)) = &self.drawn {
            if *scale == scale_percent && *drawn_turns == turns {
                return Some(Arc::clone(spans));
            }
        }
        let spans = Arc::new(swung_spans(
            &appearance.cursor,
            swing,
            &turns,
            scale_percent,
        )?);
        self.drawn = Some((scale_percent, turns, Arc::clone(&spans)));
        Some(spans)
    }
}

impl super::Runtime {
    /// The cursor as it is shown now, drawn for the display holding the
    /// pointer, for a capture composing the screen as the person sees it.
    pub(super) fn shown_cursor(&mut self) -> Vec<CursorSpan> {
        let pointer = self.model.pointer();
        let wayland = &mut self.wayland;
        let scale_percent = wayland
            .desktop_outputs
            .iter()
            .position(|output| output.contains(pointer))
            .and_then(|index| wayland.desktop_displays.get(index))
            .map_or(100, |display| display.scale_percent);
        let swung = wayland
            .cursor_swing
            .spans(&wayland.desktop_appearance, scale_percent);
        shown(&wayland.desktop_appearance.cursor, swung.as_ref()).to_vec()
    }

    /// Gives a swinging pointer a turn of `per_unit_mass(physics)` thousandths
    /// of a radian per second for unit weight, and draws the display holding
    /// it again so the turn starts at once.
    pub(super) fn kick_cursor_swing(
        &mut self,
        per_unit_mass: impl FnOnce(&crate::desktop_protocol::CursorSwingPhysics) -> f64,
    ) {
        let Some(physics) = self
            .wayland
            .desktop_appearance
            .cursor_swing
            .as_ref()
            .map(|swing| swing.physics)
        else {
            return;
        };
        if self.effects_disabled
            || self.wayland.desktop_appearance.scene_plane
                == crate::desktop_protocol::ScenePlane::Exclusive
        {
            return;
        }
        let wayland = &mut self.wayland;
        wayland
            .cursor_swing
            .spin(&wayland.desktop_appearance, per_unit_mass(&physics));
        let pointer = self.model.pointer();
        self.damage_outputs(|output| output.contains(pointer));
    }

    /// Plays the pointer's swing, and its sleep, up to `at`, the moment the
    /// frame being drawn is shown. The session's switch for screen effects
    /// and the exclusive plane still it too.
    pub(super) fn advance_cursor_swing(&mut self, at: Instant) {
        let pointer = self.model.pointer();
        let enabled = !self.effects_disabled
            && self.wayland.desktop_appearance.scene_plane
                != crate::desktop_protocol::ScenePlane::Exclusive;
        let drowse = self.cursor_drowse(at);
        let wayland = &mut self.wayland;
        wayland.cursor_swing.advance(
            &wayland.desktop_appearance,
            enabled,
            pointer,
            at,
            &wayland.desktop_outputs,
            drowse,
        );
    }
}

pub(super) fn shown<'a>(
    declared: &'a [CursorSpan],
    swung: Option<&'a Arc<Vec<CursorSpan>>>,
) -> &'a [CursorSpan] {
    swung.map_or(declared, |spans| spans.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::SCENE_UNITS_PER_PIXEL as PIXEL;
    use crate::desktop_protocol::{CursorSwing, CursorSwingLink, CursorSwingPhysics};
    use std::time::Duration;

    fn appearance() -> DesktopAppearance {
        let mut appearance = DesktopAppearance::default();
        let spans = appearance.cursor.len() as u32;
        appearance.cursor_swing = Some(CursorSwing {
            links: vec![CursorSwingLink::new(spans, [0, 0])],
            end: [3 * PIXEL, 10 * PIXEL],
            physics: CursorSwingPhysics {
                mass_permille: 1000,
                stiffness: 150,
                drag_permille: 4000,
                gravity: 0,
                press_spin: 12_000,
                wheel_spin: 6_000,
                bounce: false,
                joint_friction_permille: 0,
                time_scale_permille: 1_000,
                length_scale_permille: 1_000,
            },
        });
        appearance
    }

    #[test]
    fn a_carried_pointer_is_drawn_swung_and_redrawn_only_when_it_turns() {
        let start = crate::clock::behaviour();
        let appearance = appearance();
        let mut player = CursorSwingPlayer::default();
        for frame in 0..10_u32 {
            player.advance(
                &appearance,
                true,
                Point {
                    x: 100.0 + f64::from(frame) * 15.0,
                    y: 100.0,
                },
                start + Duration::from_millis(u64::from(frame) * 8),
                &[],
                Drowse::default(),
            );
        }
        assert!(player.moving());
        let first = player.spans(&appearance, 100).expect("a swung cursor");
        assert_ne!(*first, appearance.cursor);
        let again = player.spans(&appearance, 100).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        player.advance(
            &appearance,
            false,
            Point { x: 250.0, y: 100.0 },
            start + Duration::from_millis(88),
            &[],
            Drowse::default(),
        );
        assert!(!player.moving());
        assert_eq!(player.spans(&appearance, 100), None);
    }

    #[test]
    fn a_press_spins_only_a_swinging_cursor() {
        let start = crate::clock::behaviour();
        let appearance = appearance();
        let mut player = CursorSwingPlayer::default();
        let pointer = Point { x: 50.0, y: 50.0 };
        player.advance(&appearance, true, pointer, start, &[], Drowse::default());
        assert!(!player.moving());
        player.spin(&DesktopAppearance::default(), 12_000.0);
        assert!(!player.moving());
        player.spin(&appearance, 12_000.0);
        assert!(player.moving());
        player.advance(
            &appearance,
            true,
            pointer,
            start + Duration::from_millis(40),
            &[],
            Drowse::default(),
        );
        assert!(player.spans(&appearance, 150).is_some());
    }
}
