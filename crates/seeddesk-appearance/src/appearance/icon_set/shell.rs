//! Shell marks (except controls) use super::ink with legacy coordinates so "as designed" rendering
//! hits exact historical pixel samples. Style weight is applied while writing lines; corners and
//! fill finish the figure.

use super::ink::{Ink, Shape, Span};
use super::sketch::{Picture, Sketch};
use super::{Design, Icon, Style};

/// Half of the square every status mark is written on. A coordinate here is
/// that many units from the mark's center, x to the right and y downward, so
/// the grid runs from `-8.0` to `8.0` on both axes.
pub const STATUS_MARK_HALF: f32 = 8.0;

/// The stroke most of these marks are drawn with, as a half-width on the
/// design grid. One weight across the group is what makes a bell, a network
/// and a microphone look like marks of the same set rather than a collection.
const STROKE: f32 = 0.9;

/// How many straight pieces one arc is written as. Sixteen is finer than the
/// coverage sampler can tell apart at the sizes a bar draws, so an arc reads
/// as a curve rather than as the polyline it is.
const ARC_STEPS: usize = 16;

/// A shell status mark: pure silhouette with no colour or visibility state, letting callers reuse
/// the same geometry across live, muted, and unresponsive states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusMark {
    Bell,
    /// The stroke through the bell while notifications are held back.
    BellSilenced,
    /// Wireless reception whole, which is the outline every reading is drawn
    /// over.
    Wireless,
    /// The same fan with only the arcs a reading really reaches lit: `0` is
    /// the dot alone and [`WIRELESS_ARCS`] is the whole of it.
    WirelessBands(u8),
    WiredNetwork,
    Bluetooth,
    /// A loudspeaker without the sound coming out of it.
    Speaker,
    SpeakerWaves,
    /// The small cross that stands where the sound would be on a muted
    /// machine.
    SpeakerMuted,
    Microphone,
    Camera,
    /// A battery's outline and terminal, which a charge is drawn inside.
    Battery,
    BatteryBolt,
    Display,
    Keyboard,
    Overflow,
    /// The cross drawn over a mark whose device is muted, switched off, or
    /// not answering.
    Cross,
    /// A plain round dot, for the marks a bar hangs in a corner of a button:
    /// unread notifications, and a microphone a program is really listening
    /// through.
    Dot,
}

impl StatusMark {
    pub const ALL: [Self; 21] = [
        Self::Bell,
        Self::BellSilenced,
        Self::Wireless,
        Self::WirelessBands(0),
        Self::WirelessBands(1),
        Self::WirelessBands(2),
        Self::WirelessBands(3),
        Self::WiredNetwork,
        Self::Bluetooth,
        Self::Speaker,
        Self::SpeakerWaves,
        Self::SpeakerMuted,
        Self::Microphone,
        Self::Camera,
        Self::Battery,
        Self::BatteryBolt,
        Self::Display,
        Self::Keyboard,
        Self::Overflow,
        Self::Cross,
        Self::Dot,
    ];
}

/// How many arcs the wireless fan stands: a reading lights the innermost of
/// them as far as the strength it states reaches, and an outline of the whole
/// fan behind them is what says how many there were to light.
pub const WIRELESS_ARCS: u8 = 3;

/// Wireless fan geometry; grid angles start at 0° right and grow downward, so 222.0..318.0 opens
/// upward around 270°.
const WIRELESS_CENTER: (f32, f32) = (0.0, 5.6);
const WIRELESS_RADII: [f32; WIRELESS_ARCS as usize] = [3.2, 6.1, 9.0];
const WIRELESS_DOT: f32 = 1.45;
const WIRELESS_FROM: f32 = 222.0;
const WIRELESS_TO: f32 = 318.0;

/// Wired network geometry; Ink::rounded_solid dilates each node by NETWORK_NODE_CORNER beyond
/// NETWORK_NODE_HALF on every side. Equal ±NETWORK_ROW spacing keeps the mark centered without
/// manual nudging.
const NETWORK_NODE_HALF: (f32, f32) = (2.3, 1.1);
const NETWORK_NODE_CORNER: f32 = 0.55;
const NETWORK_ROW: f32 = 5.7;
const NETWORK_SPREAD: f32 = 4.7;
const NETWORK_LINK: f32 = -0.5;

/// Draws a status mark on the design grid; overlapping Ink shapes union seamlessly without seams,
/// which the bell knob and network links rely on.
fn status_mark(mark: StatusMark, ink: &mut Ink) {
    match mark {
        StatusMark::Bell => bell(ink),
        StatusMark::BellSilenced => {
            ink.stroke(&[(-6.6, -6.6), (6.6, 6.6)], STROKE);
        }
        StatusMark::Wireless => wireless(ink, usize::from(WIRELESS_ARCS)),
        StatusMark::WirelessBands(arcs) => wireless(ink, usize::from(arcs)),
        StatusMark::WiredNetwork => wired_network(ink),
        StatusMark::Bluetooth => {
            ink.stroke(
                &[
                    (-3.9, -3.9),
                    (3.9, 3.9),
                    (0.0, 7.1),
                    (0.0, -7.1),
                    (3.9, -3.9),
                    (-3.9, 3.9),
                ],
                0.95,
            );
        }
        StatusMark::Speaker => {
            ink.rounded_solid(
                &[
                    (-6.8, -2.4),
                    (-3.8, -2.4),
                    (0.0, -6.6),
                    (0.0, 6.6),
                    (-3.8, 2.4),
                    (-6.8, 2.4),
                ],
                0.7,
            );
        }
        StatusMark::SpeakerWaves => {
            ink.stroke(&arc((0.0, 0.0), 3.4, -52.0, 52.0), STROKE)
                .stroke(&arc((0.0, 0.0), 6.4, -52.0, 52.0), STROKE);
        }
        StatusMark::SpeakerMuted => {
            ink.stroke(&[(1.6, -2.8), (6.4, 2.8)], 0.85)
                .stroke(&[(1.6, 2.8), (6.4, -2.8)], 0.85);
        }
        StatusMark::Microphone => {
            // The capsule is a stroke that goes almost nowhere, which is what
            // gives it its two rounded ends for free.
            ink.stroke(&[(0.0, -5.4), (0.0, -1.4)], 2.1)
                .stroke(&arc((0.0, -1.6), 4.3, 0.0, 180.0), STROKE)
                .stroke(&[(0.0, 2.9), (0.0, 5.6)], STROKE)
                .stroke(&[(-3.4, 6.5), (3.4, 6.5)], STROKE);
        }
        StatusMark::Camera => {
            ink.closed_stroke(
                &[(-6.1, -2.6), (6.1, -2.6), (6.1, 4.8), (-6.1, 4.8)],
                STROKE,
            )
            .annulus((0.0, 1.1), 2.3 - STROKE, 2.3 + STROKE)
            .stroke(
                &[(-2.9, -2.6), (-1.9, -4.5), (1.9, -4.5), (2.9, -2.6)],
                STROKE,
            );
        }
        StatusMark::Battery => {
            ink.closed_stroke(
                &[(-6.8, -3.2), (4.8, -3.2), (4.8, 3.2), (-6.8, 3.2)],
                STROKE,
            )
            .rounded_solid(&[(4.4, -1.7), (7.1, -1.7), (7.1, 1.7), (4.4, 1.7)], 0.5);
        }
        // The bolt stands inside the battery's outline rather than over its
        // edge, centered on the same body the charge is drawn along.
        StatusMark::BatteryBolt => {
            ink.rounded_solid(
                &[
                    (0.6, -2.1),
                    (-2.8, 0.4),
                    (-1.0, 0.4),
                    (-2.6, 2.1),
                    (0.8, -0.4),
                    (-1.0, -0.4),
                ],
                0.25,
            );
        }
        StatusMark::Display => {
            ink.closed_stroke(
                &[(-7.0, -5.4), (7.0, -5.4), (7.0, 3.0), (-7.0, 3.0)],
                STROKE,
            )
            .stroke(&[(-4.0, 6.6), (4.0, 6.6)], STROKE)
            .stroke(&[(0.0, 3.6), (0.0, 5.8)], 1.1);
        }
        StatusMark::Keyboard => keyboard(ink),
        StatusMark::Overflow => {
            ink.disc((-5.0, 0.0), 1.3)
                .disc((0.0, 0.0), 1.3)
                .disc((5.0, 0.0), 1.3);
        }
        StatusMark::Cross => {
            ink.stroke(&[(-5.4, -5.4), (5.4, 5.4)], STROKE)
                .stroke(&[(-5.4, 5.4), (5.4, -5.4)], STROKE);
        }
        StatusMark::Dot => {
            ink.disc((0.0, 0.0), 6.4);
        }
    }
}

fn bell(ink: &mut Ink) {
    // The whole drawing sits this far down the grid, so the button above the
    // dome and the clapper below the rim reach equally far from the center.
    const DROP: f32 = 0.2;
    let mut outline = vec![(-6.1, 3.5 + DROP), (-4.5, 2.1 + DROP)];
    outline.extend(arc((0.0, -0.8 + DROP), 4.5, 180.0, 360.0));
    outline.extend([(4.5, 2.1 + DROP), (6.1, 3.5 + DROP)]);
    ink.closed_stroke(&outline, STROKE)
        .disc((0.0, -5.9 + DROP), 1.15)
        .stroke(&arc((0.0, 3.5 + DROP), 1.9, 0.0, 180.0), STROKE);
}

/// Keys use zero-length strokes instead of solids so style corner rules apply without hollowing.
fn keyboard(ink: &mut Ink) {
    // Shifts rows by 0.5px at bar scale so keys land on whole pixel rows.
    const DROP: f32 = 0.4;
    // The body's middle line, which its stroke reaches `STROKE` either side
    // of, and how round its corners are.
    const BODY_HALF: (f32, f32) = (7.0, 5.1);
    const BODY_CORNER: f32 = 1.6;
    // The three rows stand evenly inside the body, with as much room between
    // two of them as a key is tall.
    const ROW: f32 = 2.4;
    // How far apart the keys along a row stand, and how far each reaches
    // from its middle: two pixels wide with one between, at the bar's size.
    const KEY_PITCH: f32 = 2.4;
    const KEY: f32 = 0.8;
    // How far right of the gaps in the row above the middle row's keys
    // stand: half a pixel at the bar's size, as a real keyboard's lower rows
    // are shifted right, which puts them on whole pixels as well.
    const STAGGER: f32 = 0.4;
    // Where the space bar's middle line ends: its rounded ends stop just
    // short of the outer keys' edges in the row above, on whole pixels at the
    // bar's size.
    const SPACE: f32 = 2.0;
    let (wide, tall) = BODY_HALF;
    let (inner_wide, inner_tall) = (wide - BODY_CORNER, tall - BODY_CORNER);
    let mut body = arc((-inner_wide, -inner_tall + DROP), BODY_CORNER, 180.0, 270.0);
    body.extend(arc(
        (inner_wide, -inner_tall + DROP),
        BODY_CORNER,
        270.0,
        360.0,
    ));
    body.extend(arc((inner_wide, inner_tall + DROP), BODY_CORNER, 0.0, 90.0));
    body.extend(arc(
        (-inner_wide, inner_tall + DROP),
        BODY_CORNER,
        90.0,
        180.0,
    ));
    ink.closed_stroke(&body, STROKE);
    for column in [-1.5_f32, -0.5, 0.5, 1.5] {
        ink.stroke(&[(column * KEY_PITCH, -ROW + DROP)], KEY);
    }
    for column in [-1.0_f32, 0.0, 1.0] {
        ink.stroke(&[(column * KEY_PITCH + STAGGER, DROP)], KEY);
    }
    ink.stroke(&[(-SPACE, ROW + DROP), (SPACE, ROW + DROP)], KEY);
}

fn wireless(ink: &mut Ink, arcs: usize) {
    ink.disc(WIRELESS_CENTER, WIRELESS_DOT);
    for radius in WIRELESS_RADII.iter().copied().take(arcs) {
        ink.stroke(
            &arc(WIRELESS_CENTER, radius, WIRELESS_FROM, WIRELESS_TO),
            STROKE,
        );
    }
}

fn wired_network(ink: &mut Ink) {
    // Where a link stops and a node takes over. The two overlap rather than
    // meet, which the union costs nothing for and which is what keeps the
    // joint from showing at a size where a hairline of background would.
    let reach = NETWORK_NODE_HALF.1 + NETWORK_NODE_CORNER;
    let node = |ink: &mut Ink, x: f32, y: f32| {
        let (half_wide, half_tall) = NETWORK_NODE_HALF;
        ink.rounded_solid(
            &[
                (x - half_wide, y - half_tall),
                (x + half_wide, y - half_tall),
                (x + half_wide, y + half_tall),
                (x - half_wide, y + half_tall),
            ],
            NETWORK_NODE_CORNER,
        );
    };
    node(ink, 0.0, -NETWORK_ROW);
    node(ink, -NETWORK_SPREAD, NETWORK_ROW);
    node(ink, NETWORK_SPREAD, NETWORK_ROW);
    // The stem the top node hangs by, and then the link with the whole of the
    // lower pair's drops written into the same polyline: one stroke whose
    // corners are the round joins it already draws.
    ink.stroke(&[(0.0, -NETWORK_ROW + reach), (0.0, NETWORK_LINK)], STROKE)
        .stroke(
            &[
                (-NETWORK_SPREAD, NETWORK_ROW - reach),
                (-NETWORK_SPREAD, NETWORK_LINK),
                (NETWORK_SPREAD, NETWORK_LINK),
                (NETWORK_SPREAD, NETWORK_ROW - reach),
            ],
            STROKE,
        );
}

fn arc(center: (f32, f32), radius: f32, from: f32, to: f32) -> Vec<(f32, f32)> {
    (0..=ARC_STEPS)
        .map(|step| {
            let fraction = step as f32 / ARC_STEPS as f32;
            let angle = (from + (to - from) * fraction).to_radians();
            (
                center.0 + radius * angle.cos(),
                center.1 + radius * angle.sin(),
            )
        })
        .collect()
}

// Title-bar buttons in logical pixels from center: half-integer edges fall between logical pixels
// so unscaled displays render crisp whole pixels while scaled displays resample the same
// silhouette.

pub const TITLE_MARK_HALF_EXTENT: f32 = 6.0;
pub const TITLE_MARK_HALF: f32 = 4.5;
pub const TITLE_MARK_STROKE: f32 = 1.0;
pub const RESTORE_MARK_HALF: f32 = 3.0;
pub const RESTORE_MARK_OFFSET: f32 = 1.5;
/// The close mark's stroke reaches from corner to corner of the same square.
/// It is drawn as thick as an upright line rather than thinner, because a
/// diagonal lays less of itself inside each pixel and comes out paler for it.
pub const CLOSE_MARK_REACH: f32 = 3.5;
pub const CLOSE_MARK_STROKE: f32 = 1.0;

fn square_frame(ink: &mut Ink, center: (f32, f32), half: f32) {
    let inner = half - TITLE_MARK_STROKE * ink.weight();
    ink.solid_box(Span::around(center.0, half), Span::around(center.1, half))
        .cut(|ink| {
            ink.solid_box(Span::around(center.0, inner), Span::around(center.1, inner));
        });
}

fn title_mark(icon: Icon, ink: &mut Ink) {
    match icon {
        Icon::Minimize => {
            let half = TITLE_MARK_STROKE / 2.0 * ink.weight();
            ink.solid_box(Span::around(0.0, TITLE_MARK_HALF), Span::around(0.0, half));
        }
        Icon::Maximize => square_frame(ink, (0.0, 0.0), TITLE_MARK_HALF),
        // Two overlapping windows: the back frame is cut where the front window sits so the pair
        // reads as occlusion rather than a lattice.
        Icon::Restore => {
            let front = (-RESTORE_MARK_OFFSET, RESTORE_MARK_OFFSET);
            let back = (RESTORE_MARK_OFFSET, -RESTORE_MARK_OFFSET);
            square_frame(ink, back, RESTORE_MARK_HALF);
            ink.cut(|ink| {
                ink.solid_box(
                    Span::around(front.0, RESTORE_MARK_HALF),
                    Span::around(front.1, RESTORE_MARK_HALF),
                );
            });
            ink.layer();
            square_frame(ink, front, RESTORE_MARK_HALF);
        }
        _ => {
            ink.segment(
                (-CLOSE_MARK_REACH, -CLOSE_MARK_REACH),
                (CLOSE_MARK_REACH, CLOSE_MARK_REACH),
                CLOSE_MARK_STROKE,
            )
            .segment(
                (-CLOSE_MARK_REACH, CLOSE_MARK_REACH),
                (CLOSE_MARK_REACH, -CLOSE_MARK_REACH),
                CLOSE_MARK_STROKE,
            );
        }
    }
}

pub const MENU_MARK_HALF_EXTENT: f32 = 6.0;

pub const SEARCH_LENS_CENTER: (f32, f32) = (-1.5, -1.5);
pub const SEARCH_LENS_INNER: f32 = 2.6;
pub const SEARCH_LENS_OUTER: f32 = 4.0;
pub const SEARCH_HANDLE: ((f32, f32), (f32, f32)) = ((1.4, 1.4), (4.5, 4.5));
pub const SEARCH_HANDLE_STROKE: f32 = 0.9;

fn power(ink: &mut Ink) {
    // Scale gap with stem weight so heavier lines never close the top opening.
    let gap = 2.5 + (ink.weight() - 1.0) * 1.5;
    let stem = 1.5 * ink.weight();
    ink.annulus((0.0, 0.0), 4.5, 6.5)
        .cut(|ink| {
            ink.solid_box(Span::around(0.0, gap), Span::below(0.0));
        })
        .layer()
        .solid_box(
            Span::around(0.0, stem),
            Span::from_until(-MENU_MARK_HALF_EXTENT - 0.5, -0.5),
        );
}

fn search(ink: &mut Ink) {
    let (start, end) = SEARCH_HANDLE;
    ink.annulus(SEARCH_LENS_CENTER, SEARCH_LENS_INNER, SEARCH_LENS_OUTER)
        .segment(start, end, SEARCH_HANDLE_STROKE);
}

/// The mark the shell draws for a program it has no picture of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProgramMark {
    Terminal,
    /// The Mutator: a double helix with one rung slipped.
    Mutator,
    /// Any other program: an empty window with a title band.
    Plain,
}

impl ProgramMark {
    pub const ALL: [Self; 3] = [Self::Terminal, Self::Mutator, Self::Plain];
}

/// Shared window frame in logical pixels from center: half-integer extents align edges between
/// logical pixels for crisp 1x rendering and identical resampled silhouettes when scaled.
pub const WINDOW_ICON_SCREEN_HALF_WIDTH: f32 = 9.5;
pub const WINDOW_ICON_SCREEN_HALF_HEIGHT: f32 = 8.5;
pub const WINDOW_ICON_FRAME: f32 = 2.0;

pub const PLAIN_ICON_TITLE_BOTTOM: f32 = -3.5;

pub const TERMINAL_ICON_CHEVRON: &[(f32, f32, f32, f32)] =
    &[(-6.0, -3.0, -2.5, 0.0), (-6.0, 3.0, -2.5, 0.0)];
pub const TERMINAL_ICON_STROKE: f32 = 1.3;
pub const TERMINAL_ICON_CURSOR: (f32, f32, f32, f32) = (0.5, 3.5, 6.5, 5.5);

/// Mutator double-helix rail extents in logical pixels from center; placing the twist at center
/// with rungs outside keeps the crossing from reading as a waist.
pub const MUTATOR_ICON_RAIL: f32 = 6.5;
pub const MUTATOR_ICON_TWIST: f32 = 4.0;
pub const MUTATOR_ICON_END: f32 = 7.5;
/// Diagonal strands are thicker than upright lines to match perceived brightness at small sizes.
pub const MUTATOR_ICON_LINE: f32 = 1.0;
pub const MUTATOR_ICON_STRAND: f32 = 1.3;
/// The row the rung that still pairs the rails runs along, from one rail to the
/// other. Keeping one rung whole is what makes the broken one read as a pair
/// pulled apart rather than as the way this ladder is built.
pub const MUTATOR_ICON_PAIRED_RUNG: f32 = -5.5;
/// Slipped rung halves as (y, x_start, x_end): vertically offset by a stroke width and stopping
/// short of x=0 so the broken bar reads as two separated halves.
pub const MUTATOR_ICON_SLIPPED_RUNG: &[(f32, f32, f32)] = &[(3.5, -6.5, -1.5), (5.5, 1.5, 6.5)];

fn window_frame(ink: &mut Ink) {
    let frame = WINDOW_ICON_FRAME * ink.weight();
    ink.solid_box(
        Span::around(0.0, WINDOW_ICON_SCREEN_HALF_WIDTH),
        Span::around(0.0, WINDOW_ICON_SCREEN_HALF_HEIGHT),
    )
    .cut(|ink| {
        ink.solid_box(
            Span::around(0.0, WINDOW_ICON_SCREEN_HALF_WIDTH - frame),
            Span::around(0.0, WINDOW_ICON_SCREEN_HALF_HEIGHT - frame),
        );
    });
}

fn program(mark: ProgramMark, ink: &mut Ink) {
    match mark {
        ProgramMark::Plain => {
            window_frame(ink);
            ink.layer()
                .solid_box(
                    Span::around(0.0, WINDOW_ICON_SCREEN_HALF_WIDTH),
                    Span::around(0.0, WINDOW_ICON_SCREEN_HALF_HEIGHT),
                )
                .cut(|ink| {
                    ink.solid_box(Span::all(), Span::above(PLAIN_ICON_TITLE_BOTTOM));
                });
        }
        ProgramMark::Terminal => {
            window_frame(ink);
            ink.layer();
            for (x, y, tip_x, tip_y) in TERMINAL_ICON_CHEVRON {
                ink.segment((*x, *y), (*tip_x, *tip_y), TERMINAL_ICON_STROKE);
            }
            let (left, top, right, bottom) = TERMINAL_ICON_CURSOR;
            ink.solid_box(Span::between(left, right), Span::between(top, bottom));
        }
        // Mutator icon rationale: mirrors a double helix with a single asymmetrically slipped rung
        // to draw the eye to a mutated copy of the desktop.
        ProgramMark::Mutator => {
            // folded_layer() mirrors one quadrant's rail and twist segments across all four
            // quadrants; the rungs are drawn separately at their true coordinates.
            ink.folded_layer()
                .segment(
                    (MUTATOR_ICON_RAIL, MUTATOR_ICON_TWIST),
                    (MUTATOR_ICON_RAIL, MUTATOR_ICON_END),
                    MUTATOR_ICON_LINE,
                )
                .segment(
                    (-MUTATOR_ICON_RAIL, -MUTATOR_ICON_TWIST),
                    (MUTATOR_ICON_RAIL, MUTATOR_ICON_TWIST),
                    MUTATOR_ICON_STRAND,
                );
            let line = MUTATOR_ICON_LINE * ink.weight();
            ink.layer().solid_box(
                Span::around(0.0, MUTATOR_ICON_RAIL),
                Span::around(MUTATOR_ICON_PAIRED_RUNG, line),
            );
            for (row, left, right) in MUTATOR_ICON_SLIPPED_RUNG {
                ink.solid_box(Span::between(*left, *right), Span::around(*row, line));
            }
        }
    }
}

/// The triangle under the warning count, inset by its rounded reach. Dilating
/// this smaller triangle by [`WARNING_BADGE_ROUNDING`] makes every vertex a
/// circular corner while leaving both long sides perfectly straight.
pub const WARNING_BADGE_CORE: &[(f32, f32)] = &[(0.0, -9.3), (10.8, 8.7), (-10.8, 8.7)];
pub const WARNING_BADGE_ROUNDING: f32 = 1.7;
pub const WARNING_BADGE_HALF_WIDTH: f32 = 13.0;
pub const WARNING_BADGE_HALF_HEIGHT: f32 = 11.0;

// PatchMark icons render as exact logical-pixel rectangles when drawn "as designed", and fall back
// to sampled Ink figures (weighted, cornered, and hollowed) under all other styles.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatchMark {
    SwitcherTerminal,
    SwitcherPlain,
    /// The desktop's folder: a back panel with a tab, and a front panel
    /// over it, each in its own colour.
    FolderBack,
    FolderFront,
    /// The desktop's document: the page, and the darker corner folded off
    /// it with three ruled lines.
    FilePage,
    FileMark,
    Brightness,
    CapsLock,
    Picture,
    MenuCheck,
    Submenu,
    StepLeft,
    StepRight,
}

impl PatchMark {
    pub const ALL: [Self; 13] = [
        Self::SwitcherTerminal,
        Self::SwitcherPlain,
        Self::FolderBack,
        Self::FolderFront,
        Self::FilePage,
        Self::FileMark,
        Self::Brightness,
        Self::CapsLock,
        Self::Picture,
        Self::MenuCheck,
        Self::Submenu,
        Self::StepLeft,
        Self::StepRight,
    ];

    /// How wide and how tall the grid the mark is designed on is, in logical
    /// pixels.
    #[must_use]
    pub const fn size(self) -> (i32, i32) {
        match self {
            Self::SwitcherTerminal | Self::SwitcherPlain => (32, 28),
            Self::FolderBack | Self::FolderFront | Self::FilePage | Self::FileMark => (32, 26),
            Self::Brightness | Self::CapsLock | Self::Picture => (20, 20),
            Self::MenuCheck => (6, 6),
            Self::Submenu | Self::StepLeft | Self::StepRight => (5, 9),
        }
    }

    /// The rectangles the mark is designed as, each `(x, y, width, height)`
    /// from the grid's top-left corner: exactly what the shell lays down for
    /// it under a style drawing the set as designed.
    #[must_use]
    pub const fn rects(self) -> &'static [(i32, i32, i32, i32)] {
        match self {
            Self::SwitcherTerminal => &[
                (0, 0, 32, 2),
                (0, 26, 32, 2),
                (0, 2, 2, 24),
                (30, 2, 2, 24),
                (2, 7, 28, 2),
                (7, 13, 3, 2),
                (10, 15, 3, 2),
                (7, 17, 3, 2),
                (14, 17, 10, 2),
            ],
            Self::SwitcherPlain => &[
                (0, 0, 32, 2),
                (0, 26, 32, 2),
                (0, 2, 2, 24),
                (30, 2, 2, 24),
                (2, 2, 28, 5),
                (6, 13, 20, 2),
                (6, 18, 13, 2),
            ],
            Self::FolderBack => &[(0, 0, 14, 4), (0, 3, 32, 23)],
            Self::FolderFront => &[(0, 8, 32, 18)],
            Self::FilePage => &[(4, 0, 24, 26)],
            Self::FileMark => &[
                (21, 0, 7, 7),
                (8, 10, 16, 2),
                (8, 15, 16, 2),
                (8, 20, 10, 2),
            ],
            Self::Brightness => &[
                (7, 7, 6, 6),
                (9, 1, 2, 3),
                (9, 16, 2, 3),
                (1, 9, 3, 2),
                (16, 9, 3, 2),
                (3, 3, 3, 2),
                (14, 15, 3, 2),
                (14, 3, 3, 2),
                (3, 15, 3, 2),
            ],
            Self::CapsLock => &[
                (9, 2, 2, 2),
                (7, 4, 6, 2),
                (5, 6, 10, 2),
                (8, 8, 4, 4),
                (5, 14, 10, 3),
            ],
            Self::Picture => &[
                (2, 3, 16, 2),
                (2, 15, 16, 2),
                (2, 5, 2, 10),
                (16, 5, 2, 10),
                (12, 6, 3, 3),
                (5, 12, 4, 3),
                (8, 10, 5, 5),
            ],
            Self::MenuCheck => &[(0, 0, 6, 6)],
            Self::Submenu => &[
                (0, 0, 1, 9),
                (1, 1, 1, 7),
                (2, 2, 1, 5),
                (3, 3, 1, 3),
                (4, 4, 1, 1),
            ],
            Self::StepLeft => &[
                (4, 0, 1, 1),
                (3, 1, 2, 1),
                (2, 2, 3, 1),
                (1, 3, 4, 1),
                (0, 4, 5, 1),
                (1, 5, 4, 1),
                (2, 6, 3, 1),
                (3, 7, 2, 1),
                (4, 8, 1, 1),
            ],
            Self::StepRight => &[
                (0, 0, 1, 1),
                (0, 1, 2, 1),
                (0, 2, 3, 1),
                (0, 3, 4, 1),
                (0, 4, 5, 1),
                (0, 5, 4, 1),
                (0, 6, 3, 1),
                (0, 7, 2, 1),
                (0, 8, 1, 1),
            ],
        }
    }

    /// The solid a mark stepped out in rows or columns of pixels stands
    /// for, as the corners of a polygon on its grid: what is drawn in its
    /// place under any style but the designed one.
    const fn solid(self) -> Option<&'static [(f32, f32)]> {
        match self {
            Self::Submenu | Self::StepRight => Some(&[(0.0, 0.0), (5.0, 4.5), (0.0, 9.0)]),
            Self::StepLeft => Some(&[(5.0, 0.0), (0.0, 4.5), (5.0, 9.0)]),
            Self::CapsLock => Some(&[
                (10.0, 2.0),
                (15.0, 8.0),
                (12.0, 8.0),
                (12.0, 12.0),
                (8.0, 12.0),
                (8.0, 8.0),
                (5.0, 8.0),
            ]),
            _ => None,
        }
    }

    /// Whether the mark's thin rectangles are lines, which a style's weight
    /// makes heavier, rather than parts of a solid.
    const fn linework(self) -> bool {
        matches!(
            self,
            Self::SwitcherTerminal
                | Self::SwitcherPlain
                | Self::FileMark
                | Self::Brightness
                | Self::Picture
        )
    }
}

/// How thick a line of the rectangle marks is drawn, in logical pixels: the
/// two-pixel walls and rules they are designed with.
const PATCH_LINE: f32 = 2.0;

fn patch(mark: PatchMark, ink: &mut Ink) {
    let (width, height) = mark.size();
    let (middle_x, middle_y) = (width as f32 / 2.0, height as f32 / 2.0);
    let solid = mark.solid();
    let mut rects: Vec<(i32, i32, i32, i32)> = mark.rects().to_vec();
    if let Some(corners) = solid {
        let corners: Vec<(f32, f32)> = corners
            .iter()
            .map(|(x, y)| (x - middle_x, y - middle_y))
            .collect();
        ink.polygon(&corners);
        // The bar under the Caps Lock arrow is a rectangle of its own.
        rects.retain(|&(_, y, _, _)| mark == PatchMark::CapsLock && y >= 12);
    }
    let grow = (ink.weight() - 1.0) * PATCH_LINE / 2.0;
    for (x, y, rect_width, rect_height) in rects {
        let (mut left, mut top) = (x as f32 - middle_x, y as f32 - middle_y);
        let (mut right, mut bottom) = (left + rect_width as f32, top + rect_height as f32);
        if mark.linework() && rect_width.min(rect_height) as f32 <= PATCH_LINE {
            if rect_width <= rect_height {
                left -= grow;
                right += grow;
            } else {
                top -= grow;
                bottom += grow;
            }
        }
        ink.solid_box(Span::between(left, right), Span::between(top, bottom));
    }
}

pub(super) fn design(icon: Icon, style: &Style) -> Design {
    let (line, half) = match icon {
        Icon::Status(_) => (STROKE, (STATUS_MARK_HALF, STATUS_MARK_HALF)),
        Icon::Power | Icon::Search => (
            SEARCH_HANDLE_STROKE,
            (MENU_MARK_HALF_EXTENT, MENU_MARK_HALF_EXTENT),
        ),
        Icon::Program(_) => (
            MUTATOR_ICON_LINE,
            (
                WINDOW_ICON_SCREEN_HALF_WIDTH,
                WINDOW_ICON_SCREEN_HALF_HEIGHT,
            ),
        ),
        Icon::WarningBadge => (1.0, (WARNING_BADGE_HALF_WIDTH, WARNING_BADGE_HALF_HEIGHT)),
        Icon::Patch(mark) => {
            let (width, height) = mark.size();
            (PATCH_LINE / 2.0, (width as f32 / 2.0, height as f32 / 2.0))
        }
        Icon::Close | Icon::Minimize | Icon::Maximize | Icon::Restore => (
            TITLE_MARK_STROKE / 2.0,
            (TITLE_MARK_HALF_EXTENT, TITLE_MARK_HALF_EXTENT),
        ),
        Icon::Check
        | Icon::Dot
        | Icon::ArrowLeft
        | Icon::ArrowRight
        | Icon::ArrowUp
        | Icon::ArrowDown
        | Icon::Common(_)
        | Icon::Page(_) => unreachable!("{icon:?} is sketched, not written in the shell's way"),
    };
    let mut ink = Ink::new(style, line);
    match icon {
        Icon::Status(mark) => status_mark(mark, &mut ink),
        Icon::Power => power(&mut ink),
        Icon::Search => search(&mut ink),
        Icon::Program(mark) => program(mark, &mut ink),
        Icon::WarningBadge => {
            ink.rounded_solid(WARNING_BADGE_CORE, WARNING_BADGE_ROUNDING);
        }
        Icon::Patch(mark) => patch(mark, &mut ink),
        Icon::Close | Icon::Minimize | Icon::Maximize | Icon::Restore => title_mark(icon, &mut ink),
        Icon::Check
        | Icon::Dot
        | Icon::ArrowLeft
        | Icon::ArrowRight
        | Icon::ArrowUp
        | Icon::ArrowDown
        | Icon::Common(_)
        | Icon::Page(_) => unreachable!("{icon:?} is sketched, not written in the shell's way"),
    }
    Design::Ink {
        figure: ink.figure().restyled(style),
        half,
    }
}

/// One of a shell member's shapes, for the desktop's own drawings that are
/// not yet members, such as the pointer.
pub type InkShape = Shape;

/// A control's mark as a picture in the unit square: a check box's tick, a
/// choice's dot, and the triangles that say which way something goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ControlMark(pub(super) Icon);

/// How wide a control's tick is drawn, as a share of its box.
const CHECK_LINE: f64 = 0.1;

impl Picture for ControlMark {
    fn sketch(&self, s: &mut Sketch) {
        match self.0 {
            Icon::Check => {
                s.stroke(&[(0.22, 0.52), (0.42, 0.72), (0.8, 0.3)], CHECK_LINE);
            }
            Icon::Dot => {
                s.disc((0.5, 0.5), 0.25);
            }
            Icon::ArrowLeft => {
                s.fill(&[(0.65, 0.25), (0.65, 0.75), (0.3, 0.5)]);
            }
            Icon::ArrowRight => {
                s.fill(&[(0.35, 0.25), (0.35, 0.75), (0.7, 0.5)]);
            }
            Icon::ArrowUp => {
                s.fill(&[(0.25, 0.65), (0.75, 0.65), (0.5, 0.3)]);
            }
            _ => {
                s.fill(&[(0.25, 0.35), (0.75, 0.35), (0.5, 0.7)]);
            }
        }
    }
}
