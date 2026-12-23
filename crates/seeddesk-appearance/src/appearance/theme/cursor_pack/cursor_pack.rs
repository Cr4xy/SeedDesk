//! Theme-blind declarative vector cursor packs (`icons.pointer.pack`).
//!
//! A [`CursorPack`] overrides any subset of standard pointer cursor roles using bounded vector
//! geometry (polygons, safe SVG path data, polylines, circles, rings, and cutouts) plus an
//! optional corner/cap treatment ([`CursorLineStyle`]). All shapes render monochrome in the
//! theme's two-color contrast pair (`palette.shell.pointer_fill` and `pointer_outline`).

use crate::appearance::icon_set::ink::{penned, Pen, Shape};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Maximum number of cursor roles a single [`CursorPack`] may override (every [`CursorRole`]).
pub const MAX_CURSOR_PACK_ROLES: usize = CursorRole::ALL.len();

/// Maximum number of expanded raw vector shapes allowed in one cursor role before line styling.
pub const MAX_CURSOR_SHAPES: usize = 32;

/// Maximum number of polygons/shapes allowed in one cursor role (or derived `Move`) AFTER
/// `line_style` penning expands strokes/rings, preventing multi-segment penning CPU blowups.
pub const MAX_CURSOR_STYLED_SHAPES: usize = 64;

/// Maximum total post-penning vertex/edge count allowed across all shapes in one cursor role
/// (or derived `Move`), bounding per-pixel rasterization work.
pub const MAX_CURSOR_STYLED_VERTICES: usize = 160;

/// Maximum total expanded vector shapes allowed across all roles in one [`CursorPack`].
pub const MAX_CURSOR_PACK_TOTAL_SHAPES: usize = 256;

/// Maximum number of vertices allowed in a single polygon, stroke polyline, or SVG subpath.
pub const MAX_CURSOR_VERTICES: usize = 64;

/// Maximum UTF-8 byte length of an SVG path `d` string.
pub const MAX_CURSOR_PATH_BYTES: usize = 2048;

/// Minimum raw coordinate (or hotspot coordinate) in nominal cursor pixels.
pub const CURSOR_COORD_MIN: f32 = -32.0;

/// Maximum raw coordinate (or hotspot coordinate) in nominal cursor pixels.
pub const CURSOR_COORD_MAX: f32 = 48.0;

/// Maximum hotspot-relative reach AND maximum total width/height (including stroke half-width,
/// radius, and pointer outline) along either axis in nominal cursor pixels. At the maximum
/// 300% user cursor size and 3x shake growth (9x total), `28.0 * 9.0 = 252.0 <= MAX_CURSOR_EXTENT (256)`
/// logical pixels for both offset (`dx`/`dy`) and span size (`width`/`height`).
pub const MAX_CURSOR_REACH: f32 = 28.0;

/// Minimum analytic area of any individual polygon primitive, rejecting microscopic slivers.
pub const MIN_CURSOR_POLYGON_AREA: f32 = 0.25;

/// Minimum total stroke width for stroked primitives, in nominal cursor pixels.
pub const MIN_CURSOR_STROKE_WIDTH: f32 = 0.5;

/// Maximum total stroke width for stroked primitives, in nominal cursor pixels.
pub const MAX_CURSOR_STROKE_WIDTH: f32 = 12.0;

/// Minimum radius for circle and ring primitives, in nominal cursor pixels.
pub const MIN_CURSOR_RADIUS: f32 = 0.5;

/// Maximum radius for circle and ring primitives, in nominal cursor pixels.
pub const MAX_CURSOR_RADIUS: f32 = 16.0;

/// Minimum net filled area (and 1x covered pixels on the 4x4 subpixel grid) required for an
/// overridden primary pointer (`arrow`), so a theme can never hide the cursor.
pub const MIN_ARROW_FILL_AREA: f32 = 16.0;

/// Minimum net filled area (and 1x covered pixels on the 4x4 subpixel grid) required for any
/// other overridden cursor role (and derived `Move`).
pub const MIN_ROLE_FILL_AREA: f32 = 4.0;

/// Maximum Euclidean distance (in nominal cursor pixels) from the `(0, 0)` hotspot to net
/// visible primary fill for tip-aimed roles (`arrow`, `pointer`, and badged action roles).
pub const MAX_ARROW_HOTSPOT_DISTANCE: f32 = 3.0;

/// Maximum Euclidean distance (in nominal cursor pixels) from the `(0, 0)` hotspot to net
/// visible primary fill for centered / open-center roles (crosshair, text, resize, move, etc.).
pub const MAX_ROLE_HOTSPOT_DISTANCE: f32 = 6.0;

/// Matches the compositor cursor rasterizer's 4x4 subpixel sampling grid (`COVERAGE_SAMPLES`).
const VISIBILITY_SUBSAMPLES: usize = 4;

/// Minimum net-filled subsamples (out of 16) for a 1x pixel to count as genuinely covered.
const MIN_COVERED_PIXEL_HITS: u32 = 8;

/// Minimum net-filled subsamples (out of 16) for a 1x pixel to anchor hotspot proximity.
const MIN_HOTSPOT_PIXEL_HITS: u32 = 4;

/// Bounding box `[left, top, right, bottom]` occupied by all standard action badges placed at
/// `CURSOR_BADGE_AT = (18.5, 18.5)`. Overridden `arrow` cuts must stay clear of this zone when
/// any badged role inherits standard badge composition.
const BADGE_CUT_EXCLUSION_ZONE: (f32, f32, f32, f32) = (13.0, 12.5, 24.5, 24.5);

/// Core region `[left, top, right, bottom]` centered on `CURSOR_BADGE_AT = (18.5, 18.5)` where
/// standard action badges draw. Overridden `arrow` fills must stay clear of this core when any
/// badged role inherits standard badge composition.
const BADGE_FILL_CLEARANCE_CORE: (f32, f32, f32, f32) = (15.0, 15.0, 22.0, 22.0);

/// Roles that automatically compose `arrow` with a standard action badge when omitted.
const BADGED_ROLES: [CursorRole; 6] = [
    CursorRole::Progress,
    CursorRole::Help,
    CursorRole::Copy,
    CursorRole::Alias,
    CursorRole::ContextMenu,
    CursorRole::NoDrop,
];

/// How rounded stroke caps, joins, circles and rings are treated across a [`CursorPack`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorLineStyle {
    /// Keep rounded caps, joins, circles and rings as drawn.
    #[default]
    Round,
    /// Cut stroke caps, joins, circles and rings straight across with an octagon pen.
    Cut,
    /// Finish stroke caps, joins, circles and rings square to the axes.
    Square,
}

impl CursorLineStyle {
    /// Returns the icon-set [`Pen`] that applies this treatment, or `None` when shapes stay
    /// round as drawn.
    #[must_use]
    pub const fn pen(self) -> Option<Pen> {
        match self {
            Self::Round => None,
            Self::Cut => Some(Pen::Cut),
            Self::Square => Some(Pen::Square),
        }
    }

    const fn tag(self) -> u8 {
        match self {
            Self::Round => 0,
            Self::Cut => 1,
            Self::Square => 2,
        }
    }
}

/// Distinct visual cursor roles a [`CursorPack`] may override.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorRole {
    /// Primary pointer arrow (`default` is accepted as an alias on deserialization).
    /// Also composes automatically with standard action badges (`progress`, `help`, `copy`,
    /// `alias`, `context_menu`, `no_drop`) unless those roles are explicitly overridden.
    #[serde(alias = "default")]
    Arrow,
    Pointer,
    Grab,
    Grabbing,
    Text,
    /// Rotates `text` by 90 degrees automatically when omitted.
    VerticalText,
    Crosshair,
    Cell,
    /// Horizontal double-headed resize base automatically rotated to `resize_horizontal`,
    /// `resize_vertical`, `resize_nwse`, `resize_nesw`, and crossed for `move` when those
    /// roles are omitted.
    DoubleArrow,
    #[serde(alias = "ew_resize")]
    ResizeHorizontal,
    #[serde(alias = "ns_resize")]
    ResizeVertical,
    #[serde(alias = "nwse_resize")]
    ResizeNwse,
    #[serde(alias = "nesw_resize")]
    ResizeNesw,
    Move,
    Wait,
    Progress,
    Help,
    Copy,
    Alias,
    ContextMenu,
    NoDrop,
    NotAllowed,
    ZoomIn,
    ZoomOut,
}

impl CursorRole {
    pub const ALL: [Self; 24] = [
        Self::Arrow,
        Self::Pointer,
        Self::Grab,
        Self::Grabbing,
        Self::Text,
        Self::VerticalText,
        Self::Crosshair,
        Self::Cell,
        Self::DoubleArrow,
        Self::ResizeHorizontal,
        Self::ResizeVertical,
        Self::ResizeNwse,
        Self::ResizeNesw,
        Self::Move,
        Self::Wait,
        Self::Progress,
        Self::Help,
        Self::Copy,
        Self::Alias,
        Self::ContextMenu,
        Self::NoDrop,
        Self::NotAllowed,
        Self::ZoomIn,
        Self::ZoomOut,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Pointer => "pointer",
            Self::Grab => "grab",
            Self::Grabbing => "grabbing",
            Self::Text => "text",
            Self::VerticalText => "vertical_text",
            Self::Crosshair => "crosshair",
            Self::Cell => "cell",
            Self::DoubleArrow => "double_arrow",
            Self::ResizeHorizontal => "resize_horizontal",
            Self::ResizeVertical => "resize_vertical",
            Self::ResizeNwse => "resize_nwse",
            Self::ResizeNesw => "resize_nesw",
            Self::Move => "move",
            Self::Wait => "wait",
            Self::Progress => "progress",
            Self::Help => "help",
            Self::Copy => "copy",
            Self::Alias => "alias",
            Self::ContextMenu => "context_menu",
            Self::NoDrop => "no_drop",
            Self::NotAllowed => "not_allowed",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
        }
    }

    const fn min_fill_area(self) -> f32 {
        match self {
            Self::Arrow => MIN_ARROW_FILL_AREA,
            _ => MIN_ROLE_FILL_AREA,
        }
    }

    const fn max_hotspot_distance(self) -> f32 {
        match self {
            Self::Arrow
            | Self::Pointer
            | Self::Progress
            | Self::Help
            | Self::Copy
            | Self::Alias
            | Self::ContextMenu
            | Self::NoDrop => MAX_ARROW_HOTSPOT_DISTANCE,
            _ => MAX_ROLE_HOTSPOT_DISTANCE,
        }
    }
}

/// One vector primitive inside a [`CursorDrawing`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CursorShape {
    /// Filled polygon with vertices in nominal cursor pixels.
    Polygon {
        points: Vec<[f32; 2]>,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Safe SVG path subset (`M`/`m`, `L`/`l`, `H`/`h`, `V`/`v`, `Z`/`z`).
    /// Closed subpaths without `stroke_width` fill as polygons; specifying `stroke_width`
    /// strokes each subpath polyline (closed when ended with `Z`/`z`, open otherwise).
    Path {
        d: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Open or closed polyline stroked `width / 2` to either side.
    Stroke {
        points: Vec<[f32; 2]>,
        width: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        closed: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Filled disc of `radius` around `center`.
    Circle {
        center: [f32; 2],
        radius: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Stroked ring of total thickness `width` (`width / 2` to either side of `radius`).
    Ring {
        center: [f32; 2],
        radius: f32,
        width: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
}

/// Expanded hotspot-relative geometry ready for cursor rasterization.
#[derive(Clone, Debug, PartialEq)]
pub struct CursorPiece {
    pub shape: Shape,
    pub cut: bool,
}

/// Declarative vector drawing for one cursor role.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorDrawing {
    /// Hotspot offset in the drawing's coordinate space, in nominal cursor pixels.
    /// Subtracted from every primitive so the hotspot lands on `(0, 0)`.
    #[serde(default, skip_serializing_if = "is_origin")]
    pub hotspot: [f32; 2],
    /// Ordered primitives composing the cursor. Non-cut shapes union into the fill;
    /// cut shapes subtract from the fill so the outline colour shows inside.
    pub shapes: Vec<CursorShape>,
}

/// Declarative, theme-blind vector cursor pack (`icons.pointer.pack`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorPack {
    /// Cap/corner treatment applied to stroked/round shapes across the pack (including
    /// unoverridden fallback cursors and standard action badges).
    #[serde(default, skip_serializing_if = "is_default_line_style")]
    pub line_style: CursorLineStyle,
    /// Per-role overrides. Unspecified roles derive from `arrow`, `text`, or `double_arrow`
    /// where applicable, or fall back to the standard drawing styled with `line_style`.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "deserialize_roles"
    )]
    pub roles: BTreeMap<CursorRole, CursorDrawing>,
}

/// Composes a 4-way `Move` cursor from a horizontal `DoubleArrow` drawing by crossing its
/// non-cut fills with a 90-degree rotation and deduplicating 90-degree-symmetric cuts.
/// Shared by both [`CursorPack::validate_with_outline`] and desktop cursor evaluation.
#[must_use]
pub fn compose_move_pieces(double_arrow: &[CursorPiece]) -> Vec<CursorPiece> {
    let mut composed = Vec::new();
    let mut cuts = Vec::new();
    for piece in double_arrow {
        if piece.cut {
            cuts.push(piece.clone());
        } else {
            composed.push(piece.clone());
        }
    }
    let rotated_fills: Vec<CursorPiece> = composed
        .iter()
        .map(|piece| CursorPiece {
            shape: piece
                .shape
                .placed(1.0, std::f32::consts::FRAC_PI_2, (0.0, 0.0)),
            cut: false,
        })
        .collect();
    composed.extend(rotated_fills);
    for cut in cuts {
        let rotated = CursorPiece {
            shape: cut
                .shape
                .placed(1.0, std::f32::consts::FRAC_PI_2, (0.0, 0.0)),
            cut: true,
        };
        let symmetric = shapes_quarter_turn_equivalent(&cut.shape, &rotated.shape);
        composed.push(cut);
        if !symmetric {
            composed.push(rotated);
        }
    }
    composed
}

fn shapes_quarter_turn_equivalent(a: &Shape, b: &Shape) -> bool {
    const EPS: f32 = 1e-4;
    let close = |p: (f32, f32), q: (f32, f32)| (p.0 - q.0).abs() <= EPS && (p.1 - q.1).abs() <= EPS;
    let cyclic_match = |left: &[(f32, f32)], right: &[(f32, f32)]| {
        if left.len() != right.len() || left.is_empty() {
            return false;
        }
        let n = left.len();
        (0..n).any(|shift| {
            (0..n).all(|i| close(left[i], right[(i + shift) % n]))
                || (0..n).all(|i| close(left[i], right[(n + shift - i) % n]))
        })
    };
    match (a, b) {
        (Shape::Polygon(left), Shape::Polygon(right)) => cyclic_match(left, right),
        (
            Shape::Stroke {
                points: left,
                closed: true,
                ..
            },
            Shape::Stroke {
                points: right,
                closed: true,
                ..
            },
        ) => cyclic_match(left, right),
        (Shape::Disc { center: left, .. }, Shape::Disc { center: right, .. })
        | (Shape::Ring { center: left, .. }, Shape::Ring { center: right, .. }) => {
            close(*left, (0.0, 0.0)) && close(*right, (0.0, 0.0))
        }
        _ => false,
    }
}

impl CursorDrawing {
    /// Parses and validates primitive syntax/counts, returning hotspot-relative [`CursorPiece`]
    /// geometry with `self.hotspot` subtracted.
    pub fn expand(&self) -> Result<Vec<CursorPiece>, String> {
        check_coord_pair(self.hotspot, "hotspot")?;
        if self.shapes.is_empty() {
            return Err("needs at least one shape".into());
        }
        if self.shapes.len() > MAX_CURSOR_SHAPES {
            return Err(format!("may hold at most {MAX_CURSOR_SHAPES} shapes"));
        }
        let [hx, hy] = self.hotspot;
        let shift = |[x, y]: [f32; 2]| (x - hx, y - hy);
        let mut pieces = Vec::with_capacity(self.shapes.len());

        for shape in &self.shapes {
            match shape {
                CursorShape::Polygon { points, cut } => {
                    check_polygon_points(points)?;
                    let shifted: Vec<(f32, f32)> = points.iter().copied().map(shift).collect();
                    if polygon_area(&shifted) < MIN_CURSOR_POLYGON_AREA {
                        return Err(format!(
                            "polygon must have positive area of at least {MIN_CURSOR_POLYGON_AREA} sq px"
                        ));
                    }
                    pieces.push(CursorPiece {
                        shape: Shape::Polygon(shifted),
                        cut: *cut,
                    });
                }
                CursorShape::Path {
                    d,
                    stroke_width,
                    cut,
                } => {
                    if let Some(width) = *stroke_width {
                        check_stroke_width(width)?;
                    }
                    let subpaths = parse_svg_path(d)?;
                    for subpath in subpaths {
                        if let Some(width) = *stroke_width {
                            check_stroke_points(&subpath.points)?;
                            let shifted = subpath.points.into_iter().map(shift).collect();
                            pieces.push(CursorPiece {
                                shape: Shape::Stroke {
                                    points: shifted,
                                    half_width: width * 0.5,
                                    closed: subpath.closed,
                                },
                                cut: *cut,
                            });
                        } else {
                            if !subpath.closed {
                                return Err(
                                    "filled SVG path subpath must close with Z or set stroke_width"
                                        .into(),
                                );
                            }
                            check_polygon_points(&subpath.points)?;
                            let shifted: Vec<(f32, f32)> =
                                subpath.points.into_iter().map(shift).collect();
                            if polygon_area(&shifted) < MIN_CURSOR_POLYGON_AREA {
                                return Err(format!(
                                    "SVG path polygon must have positive area of at least \
                                     {MIN_CURSOR_POLYGON_AREA} sq px"
                                ));
                            }
                            pieces.push(CursorPiece {
                                shape: Shape::Polygon(shifted),
                                cut: *cut,
                            });
                        }
                        if pieces.len() > MAX_CURSOR_SHAPES {
                            return Err(format!(
                                "expands past the {MAX_CURSOR_SHAPES}-shape limit"
                            ));
                        }
                    }
                }
                CursorShape::Stroke {
                    points,
                    width,
                    closed,
                    cut,
                } => {
                    check_stroke_width(*width)?;
                    check_stroke_points(points)?;
                    let shifted = points.iter().copied().map(shift).collect();
                    pieces.push(CursorPiece {
                        shape: Shape::Stroke {
                            points: shifted,
                            half_width: *width * 0.5,
                            closed: *closed,
                        },
                        cut: *cut,
                    });
                }
                CursorShape::Circle {
                    center,
                    radius,
                    cut,
                } => {
                    check_coord_pair(*center, "circle center")?;
                    check_radius(*radius, "circle")?;
                    pieces.push(CursorPiece {
                        shape: Shape::Disc {
                            center: shift(*center),
                            radius: *radius,
                        },
                        cut: *cut,
                    });
                }
                CursorShape::Ring {
                    center,
                    radius,
                    width,
                    cut,
                } => {
                    check_coord_pair(*center, "ring center")?;
                    check_radius(*radius, "ring")?;
                    check_stroke_width(*width)?;
                    pieces.push(CursorPiece {
                        shape: Shape::Ring {
                            center: shift(*center),
                            radius: *radius,
                            half_width: *width * 0.5,
                        },
                        cut: *cut,
                    });
                }
            }
            if pieces.len() > MAX_CURSOR_SHAPES {
                return Err(format!("expands past the {MAX_CURSOR_SHAPES}-shape limit"));
            }
        }
        Ok(pieces)
    }
}

impl CursorPack {
    /// Validates the pack on its own (without adding a theme's pointer outline margin).
    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_outline(0.0)
    }

    /// Validates all roles, shape/post-penning complexity caps, finite coordinates, safe cursor
    /// bounds & width/height (including `outline` and automatic rotations for `text` and
    /// `double_arrow`), composed `Move` and badged-cursor clearance, 4x4 subpixel 1x net
    /// visibility, and hotspot proximity.
    pub fn validate_with_outline(&self, outline: f32) -> Result<(), String> {
        if !outline.is_finite() || outline < 0.0 {
            return Err("its pointer pack requires a non-negative finite outline".into());
        }
        if self.roles.len() > MAX_CURSOR_PACK_ROLES {
            return Err(format!(
                "its pointer pack may override at most {MAX_CURSOR_PACK_ROLES} roles"
            ));
        }
        let mut total_shapes = 0usize;
        let mut expanded_arrow: Option<Vec<CursorPiece>> = None;
        let mut expanded_double_arrow: Option<Vec<CursorPiece>> = None;

        for (&role, drawing) in &self.roles {
            let pieces = drawing.expand().map_err(|reason| {
                format!("its pointer pack's {} cursor {reason}", role.as_str())
            })?;
            total_shapes = total_shapes.saturating_add(pieces.len());
            if total_shapes > MAX_CURSOR_PACK_TOTAL_SHAPES {
                return Err(format!(
                    "its pointer pack may hold at most {MAX_CURSOR_PACK_TOTAL_SHAPES} shapes in total"
                ));
            }
            validate_role_pieces(role, &pieces, self.line_style, outline)?;
            if role == CursorRole::Arrow {
                expanded_arrow = Some(pieces);
            } else if role == CursorRole::DoubleArrow {
                expanded_double_arrow = Some(pieces);
            }
        }

        // When `double_arrow` is overridden without an explicit `move`, validate the composed
        // 4-way `Move` cursor (so cuts that spare `double_arrow` cannot erase `Move`, and
        // crossed geometry stays within complexity and width/height bounds).
        if let Some(double_arrow) = expanded_double_arrow {
            if !self.roles.contains_key(&CursorRole::Move) {
                let composed_move = compose_move_pieces(&double_arrow);
                validate_piece_set(
                    "move (derived from double_arrow)",
                    &composed_move,
                    &[0.0],
                    self.line_style,
                    outline,
                    CursorRole::Move.min_fill_area(),
                    CursorRole::Move.max_hotspot_distance(),
                )?;
            }
        }

        // When `arrow` is overridden and any badged action role inherits standard badge
        // composition, ensure `arrow`'s cuts cannot erase badges and its fill does not swallow
        // the badge core at `CURSOR_BADGE_AT`.
        if let Some(arrow) = expanded_arrow {
            let inherits_any_badge = BADGED_ROLES
                .iter()
                .any(|role| !self.roles.contains_key(role));
            if inherits_any_badge {
                validate_arrow_badge_clearance(&arrow, self.line_style)?;
            }
        }

        Ok(())
    }

    /// Stable, deterministic 64-bit content hash of the pack (FNV-1a with `-0.0` normalized
    /// to `+0.0`). Used to key Wayland cursor caches and trigger Xcursor regeneration on any
    /// geometry or line-style change.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut digest = OFFSET;
        let mut feed = |bytes: &[u8]| {
            for &byte in bytes {
                digest = (digest ^ u64::from(byte)).wrapping_mul(PRIME);
            }
        };
        let feed_f32 = |feed: &mut dyn FnMut(&[u8]), value: f32| {
            let normalized = if value == 0.0 { 0.0_f32 } else { value };
            feed(&normalized.to_le_bytes());
        };
        feed(b"seeddesk-cursor-pack-v1");
        feed(&[self.line_style.tag()]);
        feed(&(self.roles.len() as u64).to_le_bytes());
        for (&role, drawing) in &self.roles {
            feed(role.as_str().as_bytes());
            feed(&[0]);
            feed_f32(&mut feed, drawing.hotspot[0]);
            feed_f32(&mut feed, drawing.hotspot[1]);
            feed(&(drawing.shapes.len() as u64).to_le_bytes());
            for shape in &drawing.shapes {
                match shape {
                    CursorShape::Polygon { points, cut } => {
                        feed(&[1, u8::from(*cut)]);
                        feed(&(points.len() as u64).to_le_bytes());
                        for &[x, y] in points {
                            feed_f32(&mut feed, x);
                            feed_f32(&mut feed, y);
                        }
                    }
                    CursorShape::Path {
                        d,
                        stroke_width,
                        cut,
                    } => {
                        feed(&[2, u8::from(*cut)]);
                        feed(&(d.len() as u64).to_le_bytes());
                        feed(d.as_bytes());
                        match stroke_width {
                            Some(width) => {
                                feed(&[1]);
                                feed_f32(&mut feed, *width);
                            }
                            None => feed(&[0]),
                        }
                    }
                    CursorShape::Stroke {
                        points,
                        width,
                        closed,
                        cut,
                    } => {
                        feed(&[3, u8::from(*closed), u8::from(*cut)]);
                        feed_f32(&mut feed, *width);
                        feed(&(points.len() as u64).to_le_bytes());
                        for &[x, y] in points {
                            feed_f32(&mut feed, x);
                            feed_f32(&mut feed, y);
                        }
                    }
                    CursorShape::Circle {
                        center,
                        radius,
                        cut,
                    } => {
                        feed(&[4, u8::from(*cut)]);
                        feed_f32(&mut feed, center[0]);
                        feed_f32(&mut feed, center[1]);
                        feed_f32(&mut feed, *radius);
                    }
                    CursorShape::Ring {
                        center,
                        radius,
                        width,
                        cut,
                    } => {
                        feed(&[5, u8::from(*cut)]);
                        feed_f32(&mut feed, center[0]);
                        feed_f32(&mut feed, center[1]);
                        feed_f32(&mut feed, *radius);
                        feed_f32(&mut feed, *width);
                    }
                }
            }
        }
        digest
    }
}

fn style_pieces(
    pieces: &[CursorPiece],
    turn: f32,
    line_style: CursorLineStyle,
) -> Vec<CursorPiece> {
    let pen = line_style.pen();
    pieces
        .iter()
        .flat_map(|piece| {
            let shape = if turn == 0.0 {
                piece.shape.clone()
            } else {
                piece.shape.placed(1.0, turn, (0.0, 0.0))
            };
            let cut = piece.cut;
            match pen {
                Some(pen) => penned(shape, pen, 1.0)
                    .into_iter()
                    .map(move |shape| CursorPiece { shape, cut })
                    .collect::<Vec<_>>(),
                None => vec![CursorPiece { shape, cut }],
            }
        })
        .collect()
}

fn shape_vertex_count(shape: &Shape) -> usize {
    match shape {
        Shape::Polygon(points) | Shape::Stroke { points, .. } => points.len(),
        Shape::Segment { .. } => 2,
        Shape::Disc { .. } => 8,
        Shape::Ring { .. } | Shape::Annulus { .. } => 16,
        Shape::Box { .. } => 4,
    }
}

fn shape_analytic_area(shape: &Shape) -> f32 {
    match shape {
        Shape::Polygon(points) => polygon_area(points),
        Shape::Stroke {
            points,
            half_width,
            closed,
        } => {
            let mut length = 0.0_f32;
            for pair in points.windows(2) {
                length += (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
            }
            if *closed && points.len() > 2 {
                let last = *points.last().expect("checked len > 2");
                length += (points[0].0 - last.0).hypot(points[0].1 - last.1);
            }
            length * (2.0 * half_width) + std::f32::consts::PI * half_width * half_width
        }
        Shape::Segment {
            from,
            to,
            half_width,
        } => {
            (to.0 - from.0).hypot(to.1 - from.1) * (2.0 * half_width)
                + std::f32::consts::PI * half_width * half_width
        }
        Shape::Disc { radius, .. } => std::f32::consts::PI * radius * radius,
        Shape::Ring {
            radius, half_width, ..
        } => {
            let outer = radius + half_width;
            let inner = (radius - half_width).max(0.0);
            std::f32::consts::PI * (outer * outer - inner * inner)
        }
        Shape::Annulus { inner, outer, .. } => {
            std::f32::consts::PI * (outer * outer - inner * inner).max(0.0)
        }
        Shape::Box { x, y } => {
            let (left, right) = x.ends();
            let (top, bottom) = y.ends();
            (right - left).max(0.0) * (bottom - top).max(0.0)
        }
    }
}

fn validate_role_pieces(
    role: CursorRole,
    pieces: &[CursorPiece],
    line_style: CursorLineStyle,
    outline: f32,
) -> Result<(), String> {
    let turns: &[f32] = match role {
        CursorRole::DoubleArrow => &[
            0.0,
            std::f32::consts::FRAC_PI_4,
            std::f32::consts::FRAC_PI_2,
            -std::f32::consts::FRAC_PI_4,
        ],
        CursorRole::Text => &[0.0, std::f32::consts::FRAC_PI_2],
        _ => &[0.0],
    };
    validate_piece_set(
        role.as_str(),
        pieces,
        turns,
        line_style,
        outline,
        role.min_fill_area(),
        role.max_hotspot_distance(),
    )
}

fn validate_piece_set(
    label: &str,
    pieces: &[CursorPiece],
    turns: &[f32],
    line_style: CursorLineStyle,
    outline: f32,
    min_area: f32,
    max_hotspot_distance: f32,
) -> Result<(), String> {
    let mut fill_bounds = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    let mut has_fill = false;
    let mut analytic_fill_area = 0.0_f32;
    let mut resting_styled = Vec::new();

    for &turn in turns {
        let styled = style_pieces(pieces, turn, line_style);
        if styled.len() > MAX_CURSOR_STYLED_SHAPES {
            return Err(format!(
                "its pointer pack's {label} cursor expands to {} styled shapes, past the \
                 {MAX_CURSOR_STYLED_SHAPES}-shape limit",
                styled.len()
            ));
        }
        let vertex_count: usize = styled
            .iter()
            .map(|piece| shape_vertex_count(&piece.shape))
            .sum();
        if vertex_count > MAX_CURSOR_STYLED_VERTICES {
            return Err(format!(
                "its pointer pack's {label} cursor expands to {vertex_count} vertices after \
                 line styling, past the {MAX_CURSOR_STYLED_VERTICES}-vertex limit"
            ));
        }

        let mut union_bounds = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for piece in &styled {
            let (left, top, right, bottom) = piece.shape.bounds();
            if !(left.is_finite() && top.is_finite() && right.is_finite() && bottom.is_finite()) {
                return Err(format!(
                    "its pointer pack's {label} cursor has non-finite bounds"
                ));
            }
            if left - outline < -MAX_CURSOR_REACH
                || top - outline < -MAX_CURSOR_REACH
                || right + outline > MAX_CURSOR_REACH
                || bottom + outline > MAX_CURSOR_REACH
            {
                return Err(format!(
                    "its pointer pack's {label} cursor reaches past the ±{MAX_CURSOR_REACH} px \
                     cursor box (including outline)"
                ));
            }
            if !piece.cut {
                union_bounds = (
                    union_bounds.0.min(left - outline),
                    union_bounds.1.min(top - outline),
                    union_bounds.2.max(right + outline),
                    union_bounds.3.max(bottom + outline),
                );
            }
            if turn == 0.0 && !piece.cut {
                has_fill = true;
                analytic_fill_area += shape_analytic_area(&piece.shape);
                fill_bounds = (
                    fill_bounds.0.min(left),
                    fill_bounds.1.min(top),
                    fill_bounds.2.max(right),
                    fill_bounds.3.max(bottom),
                );
            }
        }
        if union_bounds.2.is_finite()
            && ((union_bounds.2 - union_bounds.0) > MAX_CURSOR_REACH
                || (union_bounds.3 - union_bounds.1) > MAX_CURSOR_REACH)
        {
            return Err(format!(
                "its pointer pack's {label} cursor exceeds the {MAX_CURSOR_REACH}x{MAX_CURSOR_REACH} px \
                 total size limit (including outline)"
            ));
        }
        if turn == 0.0 {
            resting_styled = styled;
        }
    }

    if !has_fill {
        return Err(format!(
            "its pointer pack's {label} cursor needs at least one filled (non-cut) shape"
        ));
    }

    if analytic_fill_area < min_area {
        return Err(format!(
            "its pointer pack's {label} cursor must have at least {min_area} sq px of primary \
             fill area"
        ));
    }

    let visibility = measure_net_visibility(&resting_styled, fill_bounds, max_hotspot_distance);
    let min_pixels = min_area.ceil() as u32;
    let net_area =
        visibility.net_subsamples as f32 / (VISIBILITY_SUBSAMPLES * VISIBILITY_SUBSAMPLES) as f32;
    if visibility.covered_pixels < min_pixels || net_area < min_area {
        return Err(format!(
            "its pointer pack's {label} cursor must cover at least {min_pixels} visible 1x \
             pixels ({min_area} sq px) of primary fill after cutouts"
        ));
    }
    if !visibility.near_hotspot {
        return Err(format!(
            "its pointer pack's {label} cursor must draw visible primary fill within \
             {max_hotspot_distance} px of its (0, 0) hotspot"
        ));
    }
    Ok(())
}

fn validate_arrow_badge_clearance(
    arrow_pieces: &[CursorPiece],
    line_style: CursorLineStyle,
) -> Result<(), String> {
    let styled = style_pieces(arrow_pieces, 0.0, line_style);
    let measured: Vec<MeasuredPiece<'_>> = styled
        .iter()
        .map(|piece| MeasuredPiece {
            piece,
            bounds: piece.shape.bounds(),
        })
        .collect();

    let (cut_l, cut_t, cut_r, cut_b) = BADGE_CUT_EXCLUSION_ZONE;
    let (fill_l, fill_t, fill_r, fill_b) = BADGE_FILL_CLEARANCE_CORE;
    let step = 1.0 / VISIBILITY_SUBSAMPLES as f32;

    // Reject any `arrow` cut intersecting the action-badge zone, where it would erase standard
    // badges (`progress`, `help`, `copy`, `alias`, `context_menu`, `no_drop`).
    for entry in measured.iter().filter(|entry| entry.piece.cut) {
        let (l, t, r, b) = entry.bounds;
        if r < cut_l || l > cut_r || b < cut_t || t > cut_b {
            continue;
        }
        let x0 = l.max(cut_l).floor() as i32;
        let x1 = r.min(cut_r).ceil() as i32;
        let y0 = t.max(cut_t).floor() as i32;
        let y1 = b.min(cut_b).ceil() as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                for row in 0..VISIBILITY_SUBSAMPLES {
                    let y = (row as f32 + 0.5).mul_add(step, py as f32);
                    if y < cut_t || y > cut_b {
                        continue;
                    }
                    for col in 0..VISIBILITY_SUBSAMPLES {
                        let x = (col as f32 + 0.5).mul_add(step, px as f32);
                        if x >= cut_l && x <= cut_r && entry.piece.shape.covers(x, y) {
                            return Err(
                                "its pointer pack's arrow cursor cutout overlaps the action \
                                 badge region; keep arrow cutouts inside the arrow or override \
                                 all badged roles explicitly"
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
    }

    // Reject any `arrow` primary fill intruding into the core action-badge area, where it would
    // swallow standard action badges.
    for entry in measured.iter().filter(|entry| !entry.piece.cut) {
        let (l, t, r, b) = entry.bounds;
        if r < fill_l || l > fill_r || b < fill_t || t > fill_b {
            continue;
        }
        let x0 = l.max(fill_l).floor() as i32;
        let x1 = r.min(fill_r).ceil() as i32;
        let y0 = t.max(fill_t).floor() as i32;
        let y1 = b.min(fill_b).ceil() as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                for row in 0..VISIBILITY_SUBSAMPLES {
                    let y = (row as f32 + 0.5).mul_add(step, py as f32);
                    if y < fill_t || y > fill_b {
                        continue;
                    }
                    for col in 0..VISIBILITY_SUBSAMPLES {
                        let x = (col as f32 + 0.5).mul_add(step, px as f32);
                        if x >= fill_l && x <= fill_r && entry.piece.shape.covers(x, y) {
                            return Err(
                                "its pointer pack's arrow cursor fill overlaps the action badge \
                                 core; keep the arrow clear of (15..22, 15..22) or override all \
                                 badged roles explicitly"
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

struct MeasuredPiece<'a> {
    piece: &'a CursorPiece,
    bounds: (f32, f32, f32, f32),
}

struct NetVisibility {
    covered_pixels: u32,
    net_subsamples: u32,
    near_hotspot: bool,
}

/// Evaluates net visible fill on the exact 1x 4x4 subpixel grid used by `CursorFigure::pixel`,
/// counting genuinely covered 1x pixels (>= 8/16 net-filled subsamples), total net subsamples,
/// and whether visible primary fill appears within `max_hotspot_distance` of `(0, 0)`.
fn measure_net_visibility(
    pieces: &[CursorPiece],
    fill_bounds: (f32, f32, f32, f32),
    max_hotspot_distance: f32,
) -> NetVisibility {
    let measured: Vec<MeasuredPiece<'_>> = pieces
        .iter()
        .map(|piece| MeasuredPiece {
            piece,
            bounds: piece.shape.bounds(),
        })
        .collect();

    let x_start = fill_bounds.0.floor() as i32;
    let x_end = fill_bounds.2.ceil() as i32;
    let y_start = fill_bounds.1.floor() as i32;
    let y_end = fill_bounds.3.ceil() as i32;
    let step = 1.0 / VISIBILITY_SUBSAMPLES as f32;
    let max_dist_sq = max_hotspot_distance * max_hotspot_distance;

    let mut covered_pixels = 0u32;
    let mut net_subsamples = 0u32;
    let mut near_hotspot = false;

    for py in y_start..y_end {
        for px in x_start..x_end {
            let mut pixel_hits = 0u32;
            let mut pixel_near = false;
            for row in 0..VISIBILITY_SUBSAMPLES {
                let y = (row as f32 + 0.5).mul_add(step, py as f32);
                for col in 0..VISIBILITY_SUBSAMPLES {
                    let x = (col as f32 + 0.5).mul_add(step, px as f32);
                    let mut filled = false;
                    let mut cut = false;
                    for entry in &measured {
                        let (left, top, right, bottom) = entry.bounds;
                        if x < left || y < top || x > right || y > bottom {
                            continue;
                        }
                        if entry.piece.shape.covers(x, y) {
                            if entry.piece.cut {
                                cut = true;
                                break;
                            }
                            filled = true;
                        }
                    }
                    if filled && !cut {
                        pixel_hits += 1;
                        if !near_hotspot && !pixel_near && x * x + y * y <= max_dist_sq {
                            pixel_near = true;
                        }
                    }
                }
            }
            net_subsamples += pixel_hits;
            if pixel_hits >= MIN_COVERED_PIXEL_HITS {
                covered_pixels += 1;
            }
            if pixel_near && pixel_hits >= MIN_HOTSPOT_PIXEL_HITS {
                near_hotspot = true;
            }
        }
    }

    NetVisibility {
        covered_pixels,
        net_subsamples,
        near_hotspot,
    }
}

fn check_coord(value: f32, what: &str) -> Result<(), String> {
    if !value.is_finite() || !(CURSOR_COORD_MIN..=CURSOR_COORD_MAX).contains(&value) {
        return Err(format!(
            "{what} coordinate must be finite and between {CURSOR_COORD_MIN} and \
             {CURSOR_COORD_MAX}"
        ));
    }
    Ok(())
}

fn check_coord_pair([x, y]: [f32; 2], what: &str) -> Result<(), String> {
    check_coord(x, what)?;
    check_coord(y, what)
}

fn check_stroke_width(width: f32) -> Result<(), String> {
    if !width.is_finite() || !(MIN_CURSOR_STROKE_WIDTH..=MAX_CURSOR_STROKE_WIDTH).contains(&width) {
        return Err(format!(
            "stroke width must be between {MIN_CURSOR_STROKE_WIDTH} and {MAX_CURSOR_STROKE_WIDTH}"
        ));
    }
    Ok(())
}

fn check_radius(radius: f32, what: &str) -> Result<(), String> {
    if !radius.is_finite() || !(MIN_CURSOR_RADIUS..=MAX_CURSOR_RADIUS).contains(&radius) {
        return Err(format!(
            "{what} radius must be between {MIN_CURSOR_RADIUS} and {MAX_CURSOR_RADIUS}"
        ));
    }
    Ok(())
}

fn check_polygon_points(points: &[[f32; 2]]) -> Result<(), String> {
    if points.len() < 3 {
        return Err("polygon needs at least 3 vertices".into());
    }
    if points.len() > MAX_CURSOR_VERTICES {
        return Err(format!(
            "polygon may hold at most {MAX_CURSOR_VERTICES} vertices"
        ));
    }
    for &point in points {
        check_coord_pair(point, "polygon")?;
    }
    Ok(())
}

fn check_stroke_points(points: &[[f32; 2]]) -> Result<(), String> {
    if points.is_empty() {
        return Err("stroke needs at least 1 point".into());
    }
    if points.len() > MAX_CURSOR_VERTICES {
        return Err(format!(
            "stroke may hold at most {MAX_CURSOR_VERTICES} points"
        ));
    }
    for &point in points {
        check_coord_pair(point, "stroke")?;
    }
    Ok(())
}

fn polygon_area(points: &[(f32, f32)]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let mut doubled = 0.0_f64;
    let mut previous = *points.last().expect("checked len >= 3");
    for &(x, y) in points {
        doubled += f64::from(previous.0) * f64::from(y) - f64::from(x) * f64::from(previous.1);
        previous = (x, y);
    }
    (doubled.abs() * 0.5) as f32
}

struct SvgSubpath {
    points: Vec<[f32; 2]>,
    closed: bool,
}

/// Parses the safe SVG path subset (`M`/`m`, `L`/`l`, `H`/`h`, `V`/`v`, `Z`/`z`) into
/// subpaths with strict byte, subpath, vertex, and coordinate caps.
fn parse_svg_path(d: &str) -> Result<Vec<SvgSubpath>, String> {
    if d.len() > MAX_CURSOR_PATH_BYTES {
        return Err(format!("SVG path exceeds {MAX_CURSOR_PATH_BYTES} bytes"));
    }
    let mut parser = SvgPathParser::new(d);
    let mut subpaths: Vec<SvgSubpath> = Vec::new();
    let mut current: Option<SvgSubpath> = None;
    let mut cursor = [0.0_f32, 0.0_f32];
    let mut subpath_start = [0.0_f32, 0.0_f32];
    let mut command: Option<u8> = None;

    parser.skip_ws();
    if parser.is_eof() {
        return Err("SVG path must not be empty".into());
    }

    while !parser.is_eof() {
        let next_cmd = if parser.peek_is_alpha() {
            let ch = parser.take_byte().expect("peeked alpha");
            command = Some(ch);
            ch
        } else {
            let Some(prev) = command else {
                return Err("SVG path must begin with an M or m command".into());
            };
            match prev {
                b'M' => b'L',
                b'm' => b'l',
                b'L' | b'l' | b'H' | b'h' | b'V' | b'v' => prev,
                b'Z' | b'z' => {
                    return Err("SVG path needs a new command after Z".into());
                }
                _ => unreachable!("unsupported commands are rejected immediately"),
            }
        };

        if current.is_none() && !matches!(next_cmd, b'M' | b'm') {
            return Err("SVG path must start each subpath with M or m".into());
        }

        match next_cmd {
            b'M' | b'm' => {
                if let Some(finished) = current.take() {
                    push_subpath(&mut subpaths, finished)?;
                }
                parser.skip_ws();
                let x = parser.read_number()?;
                parser.skip_ws_or_single_comma()?;
                let y = parser.read_number()?;
                let point = if next_cmd == b'M' {
                    [x, y]
                } else {
                    [cursor[0] + x, cursor[1] + y]
                };
                check_coord_pair(point, "SVG path")?;
                cursor = point;
                subpath_start = point;
                current = Some(SvgSubpath {
                    points: vec![point],
                    closed: false,
                });
            }
            b'L' | b'l' => {
                parser.skip_ws();
                let x = parser.read_number()?;
                parser.skip_ws_or_single_comma()?;
                let y = parser.read_number()?;
                let point = if next_cmd == b'L' {
                    [x, y]
                } else {
                    [cursor[0] + x, cursor[1] + y]
                };
                check_coord_pair(point, "SVG path")?;
                cursor = point;
                push_point(current.as_mut().expect("checked current"), point)?;
            }
            b'H' | b'h' => {
                parser.skip_ws();
                let x = parser.read_number()?;
                let point = if next_cmd == b'H' {
                    [x, cursor[1]]
                } else {
                    [cursor[0] + x, cursor[1]]
                };
                check_coord_pair(point, "SVG path")?;
                cursor = point;
                push_point(current.as_mut().expect("checked current"), point)?;
            }
            b'V' | b'v' => {
                parser.skip_ws();
                let y = parser.read_number()?;
                let point = if next_cmd == b'V' {
                    [cursor[0], y]
                } else {
                    [cursor[0], cursor[1] + y]
                };
                check_coord_pair(point, "SVG path")?;
                cursor = point;
                push_point(current.as_mut().expect("checked current"), point)?;
            }
            b'Z' | b'z' => {
                let mut finished = current.take().expect("checked current");
                if finished.points.len() > 1 && finished.points.last() == Some(&subpath_start) {
                    finished.points.pop();
                }
                finished.closed = true;
                cursor = subpath_start;
                push_subpath(&mut subpaths, finished)?;
            }
            other => {
                return Err(format!(
                    "SVG path command '{}' is not supported (only M, L, H, V, Z)",
                    char::from(other)
                ));
            }
        }

        // Between implicit repeated coordinates, an optional comma may separate tuples.
        parser.skip_ws();
        if parser.peek() == Some(b',') {
            parser.take_byte();
            parser.skip_ws();
            if parser.is_eof() || parser.peek_is_alpha() || parser.peek() == Some(b',') {
                return Err("SVG path has a stray comma".into());
            }
        }
    }

    if let Some(finished) = current.take() {
        push_subpath(&mut subpaths, finished)?;
    }
    if subpaths.is_empty() {
        return Err("SVG path produced no geometry".into());
    }
    Ok(subpaths)
}

fn push_point(subpath: &mut SvgSubpath, point: [f32; 2]) -> Result<(), String> {
    if subpath.points.last() == Some(&point) {
        return Ok(());
    }
    if subpath.points.len() >= MAX_CURSOR_VERTICES {
        return Err(format!(
            "SVG path subpath may hold at most {MAX_CURSOR_VERTICES} vertices"
        ));
    }
    subpath.points.push(point);
    Ok(())
}

fn push_subpath(subpaths: &mut Vec<SvgSubpath>, subpath: SvgSubpath) -> Result<(), String> {
    if subpaths.len() >= MAX_CURSOR_SHAPES {
        return Err(format!(
            "SVG path may hold at most {MAX_CURSOR_SHAPES} subpaths"
        ));
    }
    subpaths.push(subpath);
    Ok(())
}

struct SvgPathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SvgPathParser<'a> {
    const fn new(source: &'a str) -> Self {
        Self {
            bytes: source.as_bytes(),
            pos: 0,
        }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_is_alpha(&self) -> bool {
        self.peek().is_some_and(|byte| byte.is_ascii_alphabetic())
    }

    fn take_byte(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.peek() {
            if byte.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_or_single_comma(&mut self) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(b',') {
            self.pos += 1;
            self.skip_ws();
            if self.peek() == Some(b',') {
                return Err("SVG path has duplicate commas".into());
            }
        }
        Ok(())
    }

    fn read_number(&mut self) -> Result<f32, String> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let mut digits = 0usize;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
            digits += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.pos += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return Err("SVG path expected a number".into());
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let exp_start = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut exp_digits = 0usize;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.pos += 1;
                exp_digits += 1;
            }
            if exp_digits == 0 {
                self.pos = exp_start;
                return Err("SVG path has a malformed exponent".into());
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "SVG path contains invalid UTF-8")?;
        let value: f32 = slice
            .parse()
            .map_err(|_| format!("SVG path number {slice:?} is invalid"))?;
        if !value.is_finite() {
            return Err("SVG path number must be finite".into());
        }
        Ok(value)
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_origin(point: &[f32; 2]) -> bool {
    point[0] == 0.0 && point[1] == 0.0
}

fn is_default_line_style(style: &CursorLineStyle) -> bool {
    *style == CursorLineStyle::default()
}

fn deserialize_roles<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<CursorRole, CursorDrawing>, D::Error>
where
    D: Deserializer<'de>,
{
    struct RolesVisitor;

    impl<'de> Visitor<'de> for RolesVisitor {
        type Value = BTreeMap<CursorRole, CursorDrawing>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map of cursor role names to vector cursor drawings")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut roles = BTreeMap::new();
            while let Some((role, drawing)) = map.next_entry::<CursorRole, CursorDrawing>()? {
                if roles.insert(role, drawing).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate cursor role {:?}",
                        role.as_str()
                    )));
                }
            }
            Ok(roles)
        }
    }

    deserializer.deserialize_map(RolesVisitor)
}

#[cfg(test)]
#[path = "cursor_pack_tests.rs"]
mod tests;
