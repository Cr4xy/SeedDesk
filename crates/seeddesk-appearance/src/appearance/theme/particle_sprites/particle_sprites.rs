//! Theme-blind declarative vector/SVG particle sprites (`particles.sprites`).
//!
//! A [`CustomSprite`] composes bounded geometric primitives (polygons, safe SVG `<path d="...">`
//! data, circles, rings, and strokes) in normalized `[-1.0, 1.0]` sprite space. Each shape paints
//! in painter's order with a general tone ([`SpriteTone`]), opacity, and optional cutout flag,
//! rasterizing deterministically to a compact `64x64` premultiplied RGBA8 template bitmap:
//!
//! - `R`: particle-colour tint weight (`tint * alpha`)
//! - `G`: warm-white highlight weight (`highlight * alpha`)
//! - `B`: darkened rim/edge weight (`rim * alpha`)
//! - `A`: total coverage (`alpha`)
//!
//! Normalized `[-1.0, 1.0]` maps to the interior `[1.0, 63.0]` of the `64x64` grid, leaving a
//! guaranteed 1-texel transparent border so every renderer (CPU reference, Broker GLES, and Render
//! Daemon Tier 0/1/2) evaluates identical 4-tap bilinear filtering with zero edge bleed.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum number of custom sprites a single theme may declare.
pub const MAX_CUSTOM_SPRITES: usize = 16;

/// Maximum UTF-8 byte length of a custom sprite's ASCII slug key.
pub const MAX_CUSTOM_SPRITE_KEY_BYTES: usize = 48;

/// Maximum number of raw or SVG-expanded shapes permitted in one [`CustomSprite`].
pub const MAX_CUSTOM_SPRITE_SHAPES: usize = 16;

/// Maximum number of vertices permitted in one polygon, stroke polyline, or SVG subpath.
pub const MAX_CUSTOM_SPRITE_VERTICES: usize = 64;

/// Maximum total expanded vertices across all shapes in one [`CustomSprite`] (circles/rings count
/// as 1 vertex each), bounding worst-case rasterization work.
pub const MAX_CUSTOM_SPRITE_TOTAL_VERTICES: usize = 192;

/// Maximum total expanded vertices across all custom sprites declared by a single theme.
pub const MAX_THEME_CUSTOM_SPRITE_VERTICES: usize = 1024;

/// Maximum UTF-8 byte length of an SVG path `d` string.
pub const MAX_CUSTOM_SPRITE_PATH_BYTES: usize = 2048;

/// Maximum entries retained in the process-wide content-hashed raster cache (~1 MiB worst case).
const MAX_RASTER_CACHE_ENTRIES: usize = 64;

/// Minimum stroke/ring thickness in normalized `[-1.0, 1.0]` sprite space.
pub const CUSTOM_SPRITE_MIN_WIDTH: f32 = 0.01;

/// Maximum stroke/ring thickness in normalized `[-1.0, 1.0]` sprite space.
pub const CUSTOM_SPRITE_MAX_WIDTH: f32 = 1.0;

/// Minimum circle/ring radius in normalized `[-1.0, 1.0]` sprite space.
pub const CUSTOM_SPRITE_MIN_RADIUS: f32 = 0.01;

/// Maximum circle/ring radius in normalized `[-1.0, 1.0]` sprite space.
pub const CUSTOM_SPRITE_MAX_RADIUS: f32 = 1.0;

/// Minimum analytic area of an individual filled polygon in normalized `[-1.0, 1.0]` space.
pub const CUSTOM_SPRITE_MIN_POLYGON_AREA: f32 = 1e-4;

/// Width and height of every deterministically rasterized custom sprite template bitmap.
pub const CUSTOM_SPRITE_RASTER_SIZE: u32 = 64;

/// Minimum summed alpha across the `64x64` rasterized grid (equivalent full-alpha texels) so a
/// custom sprite can never be invisible or degenerate after cutouts and opacities.
pub const CUSTOM_SPRITE_MIN_VISIBLE_ALPHA_SUM: f32 = 4.0;

/// 4x4 subpixel supersampling grid per rasterized texel.
const RASTER_SUBSAMPLES: usize = 4;

/// General shading tone for one vector shape inside a [`CustomSprite`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpriteTone {
    /// Tinted directly by the particle's own colour.
    #[default]
    Own,
    /// Blended toward warm specular white for lit facets and glints.
    Highlight,
    /// Darkened version of the particle's own colour for shaded facets.
    Shade,
    /// Darkened edge / leading tone (tinted low-value rim).
    #[serde(alias = "outline")]
    Rim,
}

impl SpriteTone {
    /// Straight `(tint, highlight, rim)` channel weights for this tone.
    /// Every tone guarantees `tint + highlight <= 1.0` and `tint + 0.08 * rim <= 1.0` so any
    /// source-over composite stays cleanly within premultiplied `[0, alpha]`.
    const fn weights(self) -> [f32; 3] {
        match self {
            Self::Own => [1.0, 0.0, 0.0],
            Self::Highlight => [0.25, 0.75, 0.0],
            Self::Shade => [0.62, 0.0, 0.0],
            Self::Rim => [0.28, 0.0, 1.0],
        }
    }

    const fn tag(self) -> u8 {
        match self {
            Self::Own => 0,
            Self::Highlight => 1,
            Self::Shade => 2,
            Self::Rim => 3,
        }
    }
}

/// One vector primitive inside a [`CustomSprite`] in normalized `[-1.0, 1.0]` sprite space.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpriteShape {
    /// Closed filled polygon with vertices in `[-1.0, 1.0]`.
    Polygon {
        points: Vec<[f32; 2]>,
        #[serde(default, skip_serializing_if = "is_default_tone")]
        tone: SpriteTone,
        #[serde(default = "default_opacity", skip_serializing_if = "is_full_opacity")]
        opacity: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Safe SVG path subset (`M`/`m`, `L`/`l`, `H`/`h`, `V`/`v`, `Z`/`z`) in `[-1.0, 1.0]`.
    /// Closed subpaths without `stroke_width` fill as polygons; setting `stroke_width` strokes
    /// each subpath polyline (closed when ended with `Z`/`z`, open otherwise).
    Path {
        d: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default, skip_serializing_if = "is_default_tone")]
        tone: SpriteTone,
        #[serde(default = "default_opacity", skip_serializing_if = "is_full_opacity")]
        opacity: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Filled disc of `radius` around `center` in `[-1.0, 1.0]`.
    Circle {
        center: [f32; 2],
        radius: f32,
        #[serde(default, skip_serializing_if = "is_default_tone")]
        tone: SpriteTone,
        #[serde(default = "default_opacity", skip_serializing_if = "is_full_opacity")]
        opacity: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Stroked ring of total thickness `width` (`width / 2` to either side of `radius`).
    Ring {
        center: [f32; 2],
        radius: f32,
        width: f32,
        #[serde(default, skip_serializing_if = "is_default_tone")]
        tone: SpriteTone,
        #[serde(default = "default_opacity", skip_serializing_if = "is_full_opacity")]
        opacity: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
    /// Open or closed polyline stroked `width / 2` to either side with round caps and joins.
    Stroke {
        points: Vec<[f32; 2]>,
        width: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        closed: bool,
        #[serde(default, skip_serializing_if = "is_default_tone")]
        tone: SpriteTone,
        #[serde(default = "default_opacity", skip_serializing_if = "is_full_opacity")]
        opacity: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        cut: bool,
    },
}

/// Declarative, theme-blind vector/SVG particle sprite definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomSprite {
    /// Ordered primitives drawn in painter's order in normalized `[-1.0, 1.0]` sprite space.
    pub shapes: Vec<SpriteShape>,
    /// Whether tumbling particles darken on edge-on and back-face orientations (`flip < 0`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub tumble_shade: bool,
}

/// Deterministically rasterized `64x64` premultiplied RGBA8 template bitmap for a [`CustomSprite`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedSprite {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub tumble_shade: bool,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy)]
struct CompiledPolygonEdge {
    y0: f32,
    y1: f32,
    x0: f32,
    inv_slope: f32,
    min_x: f32,
    max_x: f32,
}

#[derive(Clone, Copy)]
struct CompiledStrokeSegment {
    x0: f32,
    y0: f32,
    dx: f32,
    dy: f32,
    inv_len_sq: f32,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
}

enum CompiledShape {
    Polygon(Vec<CompiledPolygonEdge>),
    Stroke {
        segments: Vec<CompiledStrokeSegment>,
        hw_sq: f32,
    },
    Disc {
        cx: f32,
        cy: f32,
        r_sq: f32,
    },
    Ring {
        cx: f32,
        cy: f32,
        inner_sq: f32,
        outer_sq: f32,
    },
}

impl CompiledShape {
    fn polygon(points: &[(f32, f32)]) -> (Self, (f32, f32, f32, f32)) {
        let mut l = f32::INFINITY;
        let mut t = f32::INFINITY;
        let mut r = f32::NEG_INFINITY;
        let mut b = f32::NEG_INFINITY;
        for &(x, y) in points {
            l = l.min(x);
            t = t.min(y);
            r = r.max(x);
            b = b.max(y);
        }
        let mut edges = Vec::with_capacity(points.len());
        let mut prev = *points.last().expect("polygon has at least 3 points");
        for &curr in points {
            if curr.1 != prev.1 {
                let (a, z) = if prev.1 < curr.1 {
                    (prev, curr)
                } else {
                    (curr, prev)
                };
                edges.push(CompiledPolygonEdge {
                    y0: a.1,
                    y1: z.1,
                    x0: a.0,
                    inv_slope: (z.0 - a.0) / (z.1 - a.1),
                    min_x: a.0.min(z.0),
                    max_x: a.0.max(z.0),
                });
            }
            prev = curr;
        }
        (Self::Polygon(edges), (l, t, r, b))
    }

    fn stroke(
        points: &[(f32, f32)],
        half_width: f32,
        closed: bool,
    ) -> (Self, (f32, f32, f32, f32)) {
        let mut l = f32::INFINITY;
        let mut t = f32::INFINITY;
        let mut r = f32::NEG_INFINITY;
        let mut b = f32::NEG_INFINITY;
        let make_seg = |a: (f32, f32), z: (f32, f32)| -> CompiledStrokeSegment {
            let dx = z.0 - a.0;
            let dy = z.1 - a.1;
            let len_sq = dx * dx + dy * dy;
            CompiledStrokeSegment {
                x0: a.0,
                y0: a.1,
                dx,
                dy,
                inv_len_sq: if len_sq == 0.0 { 0.0 } else { 1.0 / len_sq },
                l: a.0.min(z.0) - half_width,
                t: a.1.min(z.1) - half_width,
                r: a.0.max(z.0) + half_width,
                b: a.1.max(z.1) + half_width,
            }
        };
        let mut segments = Vec::with_capacity(points.len());
        if points.len() == 1 {
            let seg = make_seg(points[0], points[0]);
            l = seg.l;
            t = seg.t;
            r = seg.r;
            b = seg.b;
            segments.push(seg);
        } else {
            for pair in points.windows(2) {
                let seg = make_seg(pair[0], pair[1]);
                l = l.min(seg.l);
                t = t.min(seg.t);
                r = r.max(seg.r);
                b = b.max(seg.b);
                segments.push(seg);
            }
            if closed {
                let seg = make_seg(*points.last().expect("non-empty"), points[0]);
                l = l.min(seg.l);
                t = t.min(seg.t);
                r = r.max(seg.r);
                b = b.max(seg.b);
                segments.push(seg);
            }
        }
        (
            Self::Stroke {
                segments,
                hw_sq: half_width * half_width,
            },
            (l, t, r, b),
        )
    }

    fn disc(center: [f32; 2], radius: f32) -> (Self, (f32, f32, f32, f32)) {
        (
            Self::Disc {
                cx: center[0],
                cy: center[1],
                r_sq: radius * radius,
            },
            (
                center[0] - radius,
                center[1] - radius,
                center[0] + radius,
                center[1] + radius,
            ),
        )
    }

    fn ring(center: [f32; 2], radius: f32, half_width: f32) -> (Self, (f32, f32, f32, f32)) {
        let inner = (radius - half_width).max(0.0);
        let outer = radius + half_width;
        (
            Self::Ring {
                cx: center[0],
                cy: center[1],
                inner_sq: inner * inner,
                outer_sq: outer * outer,
            },
            (
                center[0] - outer,
                center[1] - outer,
                center[0] + outer,
                center[1] + outer,
            ),
        )
    }
}

struct ExpandedPiece {
    shape: CompiledShape,
    bounds: (f32, f32, f32, f32),
    tone: SpriteTone,
    opacity: f32,
    cut: bool,
}

struct RasterCacheEntry {
    id: u64,
    key: Vec<u8>,
    raster: Arc<RasterizedSprite>,
}

#[derive(Default)]
struct RasterCache {
    entries: VecDeque<RasterCacheEntry>,
}

fn raster_cache() -> &'static Mutex<RasterCache> {
    static CACHE: OnceLock<Mutex<RasterCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RasterCache::default()))
}

/// Returns true iff `key` is a valid custom sprite ASCII slug (`1..=48` bytes, starting with
/// lowercase ASCII alphanumeric, followed by lowercase ASCII alphanumerics, `-`, or `_`).
#[must_use]
pub fn is_valid_sprite_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CUSTOM_SPRITE_KEY_BYTES {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

impl CustomSprite {
    fn canonical_encoding(&self) -> (u64, Vec<u8>) {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut key = Vec::with_capacity(64 + self.shapes.len() * 32);
        let mut digest = OFFSET;
        let mut feed = |bytes: &[u8]| {
            key.extend_from_slice(bytes);
            for &byte in bytes {
                digest = (digest ^ u64::from(byte)).wrapping_mul(PRIME);
            }
        };
        let feed_f32 = |feed: &mut dyn FnMut(&[u8]), value: f32| {
            let normalized = if value == 0.0 { 0.0_f32 } else { value };
            feed(&normalized.to_le_bytes());
        };
        feed(b"seeddesk-custom-particle-sprite-v1");
        feed(&[u8::from(self.tumble_shade)]);
        feed(&(self.shapes.len() as u64).to_le_bytes());
        for shape in &self.shapes {
            match shape {
                SpriteShape::Polygon {
                    points,
                    tone,
                    opacity,
                    cut,
                } => {
                    feed(&[1, tone.tag(), u8::from(*cut)]);
                    feed_f32(&mut feed, *opacity);
                    feed(&(points.len() as u64).to_le_bytes());
                    for &[x, y] in points {
                        feed_f32(&mut feed, x);
                        feed_f32(&mut feed, y);
                    }
                }
                SpriteShape::Path {
                    d,
                    stroke_width,
                    tone,
                    opacity,
                    cut,
                } => {
                    feed(&[2, tone.tag(), u8::from(*cut)]);
                    feed_f32(&mut feed, *opacity);
                    match stroke_width {
                        Some(width) => {
                            feed(&[1]);
                            feed_f32(&mut feed, *width);
                        }
                        None => feed(&[0]),
                    }
                    feed(&(d.len() as u64).to_le_bytes());
                    feed(d.as_bytes());
                }
                SpriteShape::Circle {
                    center,
                    radius,
                    tone,
                    opacity,
                    cut,
                } => {
                    feed(&[3, tone.tag(), u8::from(*cut)]);
                    feed_f32(&mut feed, *opacity);
                    feed_f32(&mut feed, center[0]);
                    feed_f32(&mut feed, center[1]);
                    feed_f32(&mut feed, *radius);
                }
                SpriteShape::Ring {
                    center,
                    radius,
                    width,
                    tone,
                    opacity,
                    cut,
                } => {
                    feed(&[4, tone.tag(), u8::from(*cut)]);
                    feed_f32(&mut feed, *opacity);
                    feed_f32(&mut feed, center[0]);
                    feed_f32(&mut feed, center[1]);
                    feed_f32(&mut feed, *radius);
                    feed_f32(&mut feed, *width);
                }
                SpriteShape::Stroke {
                    points,
                    width,
                    closed,
                    tone,
                    opacity,
                    cut,
                } => {
                    feed(&[5, tone.tag(), u8::from(*closed), u8::from(*cut)]);
                    feed_f32(&mut feed, *opacity);
                    feed_f32(&mut feed, *width);
                    feed(&(points.len() as u64).to_le_bytes());
                    for &[x, y] in points {
                        feed_f32(&mut feed, x);
                        feed_f32(&mut feed, y);
                    }
                }
            }
        }
        let id = if digest == 0 { 1 } else { digest };
        (id, key)
    }

    /// Stable, deterministic non-zero 64-bit FNV-1a content hash of this sprite definition
    /// (with `-0.0` normalized to `+0.0`).
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        self.canonical_encoding().0
    }

    fn expand(&self) -> Result<(Vec<ExpandedPiece>, usize), String> {
        if self.shapes.is_empty() {
            return Err("custom particle sprite needs at least one shape".into());
        }
        if self.shapes.len() > MAX_CUSTOM_SPRITE_SHAPES {
            return Err(format!(
                "custom particle sprite may hold at most {MAX_CUSTOM_SPRITE_SHAPES} shapes"
            ));
        }
        let mut pieces = Vec::with_capacity(self.shapes.len());
        let mut total_vertices = 0_usize;
        let mut has_visible_paint = false;

        let mut add_vertices = |count: usize| -> Result<(), String> {
            total_vertices = total_vertices.saturating_add(count);
            if total_vertices > MAX_CUSTOM_SPRITE_TOTAL_VERTICES {
                return Err(format!(
                    "custom particle sprite exceeds the {MAX_CUSTOM_SPRITE_TOTAL_VERTICES}-vertex \
                     total complexity budget"
                ));
            }
            Ok(())
        };

        for shape in &self.shapes {
            match shape {
                SpriteShape::Polygon {
                    points,
                    tone,
                    opacity,
                    cut,
                } => {
                    check_opacity(*opacity)?;
                    check_polygon_points(points)?;
                    add_vertices(points.len())?;
                    let tuples: Vec<(f32, f32)> = points.iter().map(|&[x, y]| (x, y)).collect();
                    if polygon_area(&tuples) < CUSTOM_SPRITE_MIN_POLYGON_AREA {
                        return Err(format!(
                            "polygon must have positive area of at least \
                             {CUSTOM_SPRITE_MIN_POLYGON_AREA}"
                        ));
                    }
                    if !*cut && *opacity > 0.0 {
                        has_visible_paint = true;
                    }
                    let (compiled, bounds) = CompiledShape::polygon(&tuples);
                    pieces.push(ExpandedPiece {
                        shape: compiled,
                        bounds,
                        tone: *tone,
                        opacity: *opacity,
                        cut: *cut,
                    });
                }
                SpriteShape::Path {
                    d,
                    stroke_width,
                    tone,
                    opacity,
                    cut,
                } => {
                    check_opacity(*opacity)?;
                    if let Some(width) = *stroke_width {
                        check_width(width)?;
                    }
                    let subpaths = parse_svg_path(d)?;
                    for subpath in subpaths {
                        let (compiled, bounds) = if let Some(width) = *stroke_width {
                            check_stroke_points(&subpath.points)?;
                            add_vertices(subpath.points.len())?;
                            let tuples: Vec<(f32, f32)> =
                                subpath.points.into_iter().map(|[x, y]| (x, y)).collect();
                            CompiledShape::stroke(&tuples, width * 0.5, subpath.closed)
                        } else {
                            if !subpath.closed {
                                return Err(
                                    "filled SVG path subpath must close with Z or set stroke_width"
                                        .into(),
                                );
                            }
                            check_polygon_points(&subpath.points)?;
                            add_vertices(subpath.points.len())?;
                            let tuples: Vec<(f32, f32)> =
                                subpath.points.into_iter().map(|[x, y]| (x, y)).collect();
                            if polygon_area(&tuples) < CUSTOM_SPRITE_MIN_POLYGON_AREA {
                                return Err(format!(
                                    "SVG path polygon must have positive area of at least \
                                     {CUSTOM_SPRITE_MIN_POLYGON_AREA}"
                                ));
                            }
                            CompiledShape::polygon(&tuples)
                        };
                        if !*cut && *opacity > 0.0 {
                            has_visible_paint = true;
                        }
                        pieces.push(ExpandedPiece {
                            shape: compiled,
                            bounds,
                            tone: *tone,
                            opacity: *opacity,
                            cut: *cut,
                        });
                        if pieces.len() > MAX_CUSTOM_SPRITE_SHAPES {
                            return Err(format!(
                                "custom particle sprite expands past the \
                                 {MAX_CUSTOM_SPRITE_SHAPES}-shape limit"
                            ));
                        }
                    }
                }
                SpriteShape::Circle {
                    center,
                    radius,
                    tone,
                    opacity,
                    cut,
                } => {
                    check_opacity(*opacity)?;
                    check_coord_pair(*center, "circle center")?;
                    check_radius(*radius, "circle")?;
                    add_vertices(1)?;
                    if !*cut && *opacity > 0.0 {
                        has_visible_paint = true;
                    }
                    let (compiled, bounds) = CompiledShape::disc(*center, *radius);
                    pieces.push(ExpandedPiece {
                        shape: compiled,
                        bounds,
                        tone: *tone,
                        opacity: *opacity,
                        cut: *cut,
                    });
                }
                SpriteShape::Ring {
                    center,
                    radius,
                    width,
                    tone,
                    opacity,
                    cut,
                } => {
                    check_opacity(*opacity)?;
                    check_coord_pair(*center, "ring center")?;
                    check_radius(*radius, "ring")?;
                    check_width(*width)?;
                    add_vertices(1)?;
                    if !*cut && *opacity > 0.0 {
                        has_visible_paint = true;
                    }
                    let (compiled, bounds) = CompiledShape::ring(*center, *radius, *width * 0.5);
                    pieces.push(ExpandedPiece {
                        shape: compiled,
                        bounds,
                        tone: *tone,
                        opacity: *opacity,
                        cut: *cut,
                    });
                }
                SpriteShape::Stroke {
                    points,
                    width,
                    closed,
                    tone,
                    opacity,
                    cut,
                } => {
                    check_opacity(*opacity)?;
                    check_width(*width)?;
                    check_stroke_points(points)?;
                    add_vertices(points.len())?;
                    if !*cut && *opacity > 0.0 {
                        has_visible_paint = true;
                    }
                    let tuples: Vec<(f32, f32)> = points.iter().map(|&[x, y]| (x, y)).collect();
                    let (compiled, bounds) = CompiledShape::stroke(&tuples, *width * 0.5, *closed);
                    pieces.push(ExpandedPiece {
                        shape: compiled,
                        bounds,
                        tone: *tone,
                        opacity: *opacity,
                        cut: *cut,
                    });
                }
            }
            if pieces.len() > MAX_CUSTOM_SPRITE_SHAPES {
                return Err(format!(
                    "custom particle sprite expands past the {MAX_CUSTOM_SPRITE_SHAPES}-shape limit"
                ));
            }
        }

        if !has_visible_paint {
            return Err(
                "custom particle sprite needs at least one non-cut shape with positive opacity"
                    .into(),
            );
        }
        Ok((pieces, total_vertices))
    }

    /// Returns the total expanded vertex count of this sprite (verifying per-sprite geometry and
    /// complexity budgets without rasterizing).
    pub fn expanded_vertex_count(&self) -> Result<usize, String> {
        self.expand().map(|(_, vertices)| vertices)
    }

    /// Validates all primitives, bounds, complexity budgets, and non-empty visible coverage
    /// (reusing the process-wide content-hashed raster cache).
    pub fn validate(&self) -> Result<(), String> {
        self.rasterize_shared().map(|_| ())
    }

    /// Validates and deterministically rasterizes this sprite to a shared `64x64` premultiplied
    /// RGBA8 template bitmap, reusing the bounded process-wide content-hashed cache so repeated
    /// validation, publication, and desktop adoption never re-rasterize identical definitions.
    pub fn rasterize_shared(&self) -> Result<Arc<RasterizedSprite>, String> {
        let (id, key) = self.canonical_encoding();
        {
            let cache = raster_cache()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hit) = cache
                .entries
                .iter()
                .find(|entry| entry.id == id && entry.key == key)
            {
                return Ok(Arc::clone(&hit.raster));
            }
        }
        let raster = Arc::new(self.rasterize_uncached(id)?);
        let mut cache = raster_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache
            .entries
            .iter()
            .find(|entry| entry.id == id && entry.key == key)
        {
            return Ok(Arc::clone(&hit.raster));
        }
        if cache.entries.len() >= MAX_RASTER_CACHE_ENTRIES {
            cache.entries.pop_front();
        }
        cache.entries.push_back(RasterCacheEntry {
            id,
            key,
            raster: Arc::clone(&raster),
        });
        Ok(raster)
    }

    /// Validates and deterministically rasterizes this sprite to a `64x64` premultiplied RGBA8
    /// template bitmap with a guaranteed 1-texel transparent outer border.
    pub fn rasterize(&self) -> Result<RasterizedSprite, String> {
        self.rasterize_shared().map(|arc| (*arc).clone())
    }

    #[cfg(test)]
    pub(crate) fn rasterize_uncached_for_test(&self) -> Result<RasterizedSprite, String> {
        let id = self.content_hash();
        self.rasterize_uncached(id)
    }

    fn rasterize_uncached(&self, id: u64) -> Result<RasterizedSprite, String> {
        enum RowShape {
            Polygon {
                start: usize,
                end: usize,
            },
            Stroke {
                start: usize,
                end: usize,
                hw_sq: f32,
            },
            Disc {
                cx: f32,
                cy: f32,
                r_sq: f32,
            },
            Ring {
                cx: f32,
                cy: f32,
                inner_sq: f32,
                outer_sq: f32,
            },
        }
        struct RowPiece {
            shape: RowShape,
            l: f32,
            r: f32,
            weights: [f32; 3],
            opacity: f32,
            cut: bool,
        }

        let (pieces, _) = self.expand()?;
        let size = CUSTOM_SPRITE_RASTER_SIZE as usize;
        let inner = (size - 2) as f32;
        let inv_inner_2 = 2.0 / inner;
        let mut rgba = vec![0_u8; size * size * 4];
        let step = 1.0 / RASTER_SUBSAMPLES as f32;
        let inv_samples = 1.0 / (RASTER_SUBSAMPLES * RASTER_SUBSAMPLES) as f32;
        let mut alpha_sum = 0.0_f32;
        let mut row_edges: Vec<CompiledPolygonEdge> =
            Vec::with_capacity(MAX_CUSTOM_SPRITE_TOTAL_VERTICES);
        let mut row_segments: Vec<CompiledStrokeSegment> =
            Vec::with_capacity(MAX_CUSTOM_SPRITE_TOTAL_VERTICES);
        let mut row_pieces: Vec<RowPiece> = Vec::with_capacity(MAX_CUSTOM_SPRITE_SHAPES);
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum TexelCover {
            Inside,
            Varying,
        }
        let mut active = [(0_usize, TexelCover::Varying); MAX_CUSTOM_SPRITE_SHAPES];

        // Leave row 0, row size-1, col 0, col size-1 strictly [0, 0, 0, 0].
        for py in 1..(size - 1) {
            let sample_y: [f32; RASTER_SUBSAMPLES] = std::array::from_fn(|row| {
                let ty = (row as f32 + 0.5).mul_add(step, py as f32);
                (ty - 1.0).mul_add(inv_inner_2, -1.0)
            });
            let y_lo = sample_y[0];
            let y_hi = sample_y[RASTER_SUBSAMPLES - 1];

            // Pre-filter polygon edges and stroke segments once per texel row so each texel only
            // touches the few primitives that actually cross this scanline band.
            row_edges.clear();
            row_segments.clear();
            row_pieces.clear();
            let mut row_has_paint = false;
            for piece in &pieces {
                let (l, t, r, b) = piece.bounds;
                if y_hi < t || y_lo > b || piece.opacity <= 0.0 {
                    continue;
                }
                let row_piece = match &piece.shape {
                    CompiledShape::Polygon(edges) => {
                        let start = row_edges.len();
                        let mut span_l = f32::INFINITY;
                        let mut span_r = f32::NEG_INFINITY;
                        for &edge in edges {
                            if edge.y1 > y_lo && edge.y0 <= y_hi {
                                row_edges.push(edge);
                                span_l = span_l.min(edge.min_x);
                                span_r = span_r.max(edge.max_x);
                            }
                        }
                        if row_edges.len() == start {
                            continue;
                        }
                        RowPiece {
                            shape: RowShape::Polygon {
                                start,
                                end: row_edges.len(),
                            },
                            l: span_l.max(l),
                            r: span_r.min(r),
                            weights: piece.tone.weights(),
                            opacity: piece.opacity,
                            cut: piece.cut,
                        }
                    }
                    CompiledShape::Stroke { segments, hw_sq } => {
                        let start = row_segments.len();
                        let mut span_l = f32::INFINITY;
                        let mut span_r = f32::NEG_INFINITY;
                        for &seg in segments {
                            if seg.b >= y_lo && seg.t <= y_hi {
                                row_segments.push(seg);
                                span_l = span_l.min(seg.l);
                                span_r = span_r.max(seg.r);
                            }
                        }
                        if row_segments.len() == start {
                            continue;
                        }
                        RowPiece {
                            shape: RowShape::Stroke {
                                start,
                                end: row_segments.len(),
                                hw_sq: *hw_sq,
                            },
                            l: span_l,
                            r: span_r,
                            weights: piece.tone.weights(),
                            opacity: piece.opacity,
                            cut: piece.cut,
                        }
                    }
                    CompiledShape::Disc { cx, cy, r_sq } => {
                        let dy = if *cy < y_lo {
                            y_lo - *cy
                        } else if *cy > y_hi {
                            *cy - y_hi
                        } else {
                            0.0
                        };
                        let rem = *r_sq - dy * dy;
                        if rem < 0.0 {
                            continue;
                        }
                        let dx = rem.sqrt();
                        RowPiece {
                            shape: RowShape::Disc {
                                cx: *cx,
                                cy: *cy,
                                r_sq: *r_sq,
                            },
                            l: *cx - dx,
                            r: *cx + dx,
                            weights: piece.tone.weights(),
                            opacity: piece.opacity,
                            cut: piece.cut,
                        }
                    }
                    CompiledShape::Ring {
                        cx,
                        cy,
                        inner_sq,
                        outer_sq,
                    } => {
                        let dy = if *cy < y_lo {
                            y_lo - *cy
                        } else if *cy > y_hi {
                            *cy - y_hi
                        } else {
                            0.0
                        };
                        let rem = *outer_sq - dy * dy;
                        if rem < 0.0 {
                            continue;
                        }
                        let dx = rem.sqrt();
                        RowPiece {
                            shape: RowShape::Ring {
                                cx: *cx,
                                cy: *cy,
                                inner_sq: *inner_sq,
                                outer_sq: *outer_sq,
                            },
                            l: *cx - dx,
                            r: *cx + dx,
                            weights: piece.tone.weights(),
                            opacity: piece.opacity,
                            cut: piece.cut,
                        }
                    }
                };
                if !row_piece.cut {
                    row_has_paint = true;
                }
                row_pieces.push(row_piece);
            }
            if !row_has_paint {
                continue;
            }

            for px in 1..(size - 1) {
                let sample_x: [f32; RASTER_SUBSAMPLES] = std::array::from_fn(|col| {
                    let tx = (col as f32 + 0.5).mul_add(step, px as f32);
                    (tx - 1.0).mul_add(inv_inner_2, -1.0)
                });
                let x_lo = sample_x[0];
                let x_hi = sample_x[RASTER_SUBSAMPLES - 1];
                let mut active_len = 0_usize;
                let mut has_paint = false;
                let mut any_varying = false;
                for (index, rp) in row_pieces.iter().enumerate() {
                    if x_hi < rp.l || x_lo > rp.r {
                        continue;
                    }
                    let cover = match rp.shape {
                        RowShape::Polygon { start, end } => {
                            let mut varying = false;
                            let mut right_crossings = 0_usize;
                            for edge in &row_edges[start..end] {
                                if edge.max_x <= x_lo {
                                    continue;
                                }
                                if edge.min_x > x_hi && edge.y0 <= y_lo && edge.y1 > y_hi {
                                    right_crossings += 1;
                                } else {
                                    varying = true;
                                    break;
                                }
                            }
                            if varying {
                                TexelCover::Varying
                            } else if right_crossings & 1 == 1 {
                                TexelCover::Inside
                            } else {
                                continue;
                            }
                        }
                        RowShape::Stroke { start, end, .. } => {
                            if !row_segments[start..end]
                                .iter()
                                .any(|seg| x_hi >= seg.l && x_lo <= seg.r)
                            {
                                continue;
                            }
                            TexelCover::Varying
                        }
                        RowShape::Disc { cx, cy, r_sq } => {
                            let nx = cx.clamp(x_lo, x_hi) - cx;
                            let ny = cy.clamp(y_lo, y_hi) - cy;
                            if nx * nx + ny * ny > r_sq {
                                continue;
                            }
                            let fx = (cx - x_lo).abs().max((cx - x_hi).abs());
                            let fy = (cy - y_lo).abs().max((cy - y_hi).abs());
                            if fx * fx + fy * fy <= r_sq {
                                TexelCover::Inside
                            } else {
                                TexelCover::Varying
                            }
                        }
                        RowShape::Ring {
                            cx,
                            cy,
                            inner_sq,
                            outer_sq,
                        } => {
                            let nx = cx.clamp(x_lo, x_hi) - cx;
                            let ny = cy.clamp(y_lo, y_hi) - cy;
                            let min_d2 = nx * nx + ny * ny;
                            let fx = (cx - x_lo).abs().max((cx - x_hi).abs());
                            let fy = (cy - y_lo).abs().max((cy - y_hi).abs());
                            let max_d2 = fx * fx + fy * fy;
                            if min_d2 > outer_sq || max_d2 < inner_sq {
                                continue;
                            }
                            if min_d2 >= inner_sq && max_d2 <= outer_sq {
                                TexelCover::Inside
                            } else {
                                TexelCover::Varying
                            }
                        }
                    };
                    if cover == TexelCover::Varying {
                        any_varying = true;
                    }
                    active[active_len] = (index, cover);
                    active_len += 1;
                    if !rp.cut {
                        has_paint = true;
                    }
                }
                if active_len == 0 || !has_paint {
                    continue;
                }
                let avg = if !any_varying {
                    // Every active shape covers all 16 subsamples uniformly: composite once.
                    let mut acc = [0.0_f32; 4];
                    for &(piece_idx, _) in &active[..active_len] {
                        let rp = &row_pieces[piece_idx];
                        let op = rp.opacity;
                        let keep = 1.0 - op;
                        if rp.cut {
                            acc = acc.map(|c| c * keep);
                        } else {
                            let w = rp.weights;
                            acc[0] = w[0].mul_add(op, acc[0] * keep);
                            acc[1] = w[1].mul_add(op, acc[1] * keep);
                            acc[2] = w[2].mul_add(op, acc[2] * keep);
                            acc[3] = op + acc[3] * keep;
                        }
                    }
                    acc.map(|c| c.clamp(0.0, 1.0))
                } else {
                    let mut sum = [0.0_f32; 4];
                    for &y in &sample_y {
                        for &x in &sample_x {
                            let mut acc = [0.0_f32; 4];
                            for &(piece_idx, cover) in &active[..active_len] {
                                let rp = &row_pieces[piece_idx];
                                let hit = if cover == TexelCover::Inside {
                                    true
                                } else if x < rp.l || x > rp.r {
                                    false
                                } else {
                                    match rp.shape {
                                        RowShape::Polygon { start, end } => {
                                            let mut inside = false;
                                            for edge in &row_edges[start..end] {
                                                if y < edge.y0 || y >= edge.y1 || x >= edge.max_x {
                                                    continue;
                                                }
                                                if x < edge.min_x
                                                    || x < (y - edge.y0)
                                                        .mul_add(edge.inv_slope, edge.x0)
                                                {
                                                    inside = !inside;
                                                }
                                            }
                                            inside
                                        }
                                        RowShape::Stroke { start, end, hw_sq } => {
                                            let mut covered = false;
                                            for seg in &row_segments[start..end] {
                                                if x < seg.l || x > seg.r || y < seg.t || y > seg.b
                                                {
                                                    continue;
                                                }
                                                let ox = x - seg.x0;
                                                let oy = y - seg.y0;
                                                let along = ((ox * seg.dx + oy * seg.dy)
                                                    * seg.inv_len_sq)
                                                    .clamp(0.0, 1.0);
                                                let px_d = ox - along * seg.dx;
                                                let py_d = oy - along * seg.dy;
                                                if px_d * px_d + py_d * py_d <= hw_sq {
                                                    covered = true;
                                                    break;
                                                }
                                            }
                                            covered
                                        }
                                        RowShape::Disc { cx, cy, r_sq } => {
                                            let dx = x - cx;
                                            let dy = y - cy;
                                            dx * dx + dy * dy <= r_sq
                                        }
                                        RowShape::Ring {
                                            cx,
                                            cy,
                                            inner_sq,
                                            outer_sq,
                                        } => {
                                            let dx = x - cx;
                                            let dy = y - cy;
                                            let d_sq = dx * dx + dy * dy;
                                            d_sq >= inner_sq && d_sq <= outer_sq
                                        }
                                    }
                                };
                                if !hit {
                                    continue;
                                }
                                let op = rp.opacity;
                                let keep = 1.0 - op;
                                if rp.cut {
                                    acc = acc.map(|c| c * keep);
                                } else {
                                    let w = rp.weights;
                                    acc[0] = w[0].mul_add(op, acc[0] * keep);
                                    acc[1] = w[1].mul_add(op, acc[1] * keep);
                                    acc[2] = w[2].mul_add(op, acc[2] * keep);
                                    acc[3] = op + acc[3] * keep;
                                }
                            }
                            for c in 0..4 {
                                sum[c] += acc[c];
                            }
                        }
                    }
                    sum.map(|c| (c * inv_samples).clamp(0.0, 1.0))
                };
                alpha_sum += avg[3];
                let a = (avg[3] * 255.0 + 0.5).floor() as u8;
                let r = ((avg[0] * 255.0 + 0.5).floor() as u8).min(a);
                let g = ((avg[1] * 255.0 + 0.5).floor() as u8).min(a);
                let b = ((avg[2] * 255.0 + 0.5).floor() as u8).min(a);
                let idx = (py * size + px) * 4;
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = a;
            }
        }

        if alpha_sum < CUSTOM_SPRITE_MIN_VISIBLE_ALPHA_SUM {
            return Err(format!(
                "custom particle sprite must have visible coverage of at least \
                 {CUSTOM_SPRITE_MIN_VISIBLE_ALPHA_SUM} equivalent texels (got {alpha_sum:.2})"
            ));
        }

        Ok(RasterizedSprite {
            id,
            width: CUSTOM_SPRITE_RASTER_SIZE,
            height: CUSTOM_SPRITE_RASTER_SIZE,
            tumble_shade: self.tumble_shade,
            rgba,
        })
    }
}

fn check_coord(value: f32, what: &str) -> Result<(), String> {
    if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
        return Err(format!(
            "{what} coordinate must be finite and within [-1.0, 1.0]"
        ));
    }
    Ok(())
}

fn check_coord_pair([x, y]: [f32; 2], what: &str) -> Result<(), String> {
    check_coord(x, what)?;
    check_coord(y, what)
}

fn check_opacity(opacity: f32) -> Result<(), String> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err("shape opacity must be finite and between 0.0 and 1.0".into());
    }
    Ok(())
}

fn check_width(width: f32) -> Result<(), String> {
    if !width.is_finite() || !(CUSTOM_SPRITE_MIN_WIDTH..=CUSTOM_SPRITE_MAX_WIDTH).contains(&width) {
        return Err(format!(
            "stroke width must be between {CUSTOM_SPRITE_MIN_WIDTH} and {CUSTOM_SPRITE_MAX_WIDTH}"
        ));
    }
    Ok(())
}

fn check_radius(radius: f32, what: &str) -> Result<(), String> {
    if !radius.is_finite()
        || !(CUSTOM_SPRITE_MIN_RADIUS..=CUSTOM_SPRITE_MAX_RADIUS).contains(&radius)
    {
        return Err(format!(
            "{what} radius must be between {CUSTOM_SPRITE_MIN_RADIUS} and {CUSTOM_SPRITE_MAX_RADIUS}"
        ));
    }
    Ok(())
}

fn check_polygon_points(points: &[[f32; 2]]) -> Result<(), String> {
    if points.len() < 3 {
        return Err("polygon needs at least 3 vertices".into());
    }
    if points.len() > MAX_CUSTOM_SPRITE_VERTICES {
        return Err(format!(
            "polygon may hold at most {MAX_CUSTOM_SPRITE_VERTICES} vertices"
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
    if points.len() > MAX_CUSTOM_SPRITE_VERTICES {
        return Err(format!(
            "stroke may hold at most {MAX_CUSTOM_SPRITE_VERTICES} points"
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

/// Parses the safe SVG path subset (`M`/`m`, `L`/`l`, `H`/`h`, `V`/`v`, `Z`/`z`) in normalized
/// `[-1.0, 1.0]` sprite space with strict byte, subpath, vertex, and coordinate bounds.
fn parse_svg_path(d: &str) -> Result<Vec<SvgSubpath>, String> {
    if d.len() > MAX_CUSTOM_SPRITE_PATH_BYTES {
        return Err(format!(
            "SVG path exceeds {MAX_CUSTOM_SPRITE_PATH_BYTES} bytes"
        ));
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
    if subpath.points.len() >= MAX_CUSTOM_SPRITE_VERTICES {
        return Err(format!(
            "SVG path subpath may hold at most {MAX_CUSTOM_SPRITE_VERTICES} vertices"
        ));
    }
    subpath.points.push(point);
    Ok(())
}

fn push_subpath(subpaths: &mut Vec<SvgSubpath>, subpath: SvgSubpath) -> Result<(), String> {
    if subpaths.len() >= MAX_CUSTOM_SPRITE_SHAPES {
        return Err(format!(
            "SVG path may hold at most {MAX_CUSTOM_SPRITE_SHAPES} subpaths"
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

const fn default_opacity() -> f32 {
    1.0
}

fn is_full_opacity(value: &f32) -> bool {
    (*value - 1.0).abs() == 0.0
}

fn is_default_tone(tone: &SpriteTone) -> bool {
    *tone == SpriteTone::default()
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
pub mod test_fixtures {
    use super::*;

    /// Declarative faceted leaded diamond sprite using only theme-blind vector primitives
    /// (base diamond, lit top-left facet, shaded bottom-right facet, specular glint, and dark
    /// leaded rim outline with tumble shading).
    #[must_use]
    pub fn faceted_leaded_diamond() -> CustomSprite {
        CustomSprite {
            tumble_shade: true,
            shapes: vec![
                SpriteShape::Polygon {
                    points: vec![[0.0, -0.96], [0.76, 0.0], [0.0, 0.96], [-0.76, 0.0]],
                    tone: SpriteTone::Own,
                    opacity: 1.0,
                    cut: false,
                },
                SpriteShape::Polygon {
                    points: vec![[0.0, -0.92], [0.0, 0.0], [-0.72, 0.0]],
                    tone: SpriteTone::Highlight,
                    opacity: 0.45,
                    cut: false,
                },
                SpriteShape::Polygon {
                    points: vec![[0.0, 0.0], [0.72, 0.0], [0.0, 0.92]],
                    tone: SpriteTone::Shade,
                    opacity: 0.9,
                    cut: false,
                },
                SpriteShape::Circle {
                    center: [-0.14, -0.22],
                    radius: 0.18,
                    tone: SpriteTone::Highlight,
                    opacity: 0.72,
                    cut: false,
                },
                SpriteShape::Stroke {
                    points: vec![[0.0, -0.92], [0.72, 0.0], [0.0, 0.92], [-0.72, 0.0]],
                    width: 0.10,
                    closed: true,
                    tone: SpriteTone::Rim,
                    opacity: 0.85,
                    cut: false,
                },
            ],
        }
    }

    /// Multi-shape sprite mixing circle, ring, stroke, and central cutout.
    #[must_use]
    pub fn slotted_medallion() -> CustomSprite {
        CustomSprite {
            tumble_shade: false,
            shapes: vec![
                SpriteShape::Circle {
                    center: [0.0, 0.0],
                    radius: 0.88,
                    tone: SpriteTone::Own,
                    opacity: 1.0,
                    cut: false,
                },
                SpriteShape::Ring {
                    center: [0.0, 0.0],
                    radius: 0.80,
                    width: 0.14,
                    tone: SpriteTone::Rim,
                    opacity: 0.8,
                    cut: false,
                },
                SpriteShape::Circle {
                    center: [0.0, 0.0],
                    radius: 0.34,
                    tone: SpriteTone::Own,
                    opacity: 1.0,
                    cut: true,
                },
                SpriteShape::Stroke {
                    points: vec![[-0.6, -0.2], [0.0, -0.6], [0.6, -0.2]],
                    width: 0.08,
                    closed: false,
                    tone: SpriteTone::Highlight,
                    opacity: 0.7,
                    cut: false,
                },
            ],
        }
    }

    /// SVG-path sprite exercising `M`/`m`/`L`/`l`/`H`/`h`/`V`/`v`/`Z` and stroked paths.
    #[must_use]
    pub fn svg_chevron_emblem() -> CustomSprite {
        CustomSprite {
            tumble_shade: true,
            shapes: vec![
                SpriteShape::Path {
                    d: "M 0 -0.9 L 0.85 0.1 h -0.35 v 0.75 H -0.5 V 0.1 l -0.35 0 Z".into(),
                    stroke_width: None,
                    tone: SpriteTone::Own,
                    opacity: 1.0,
                    cut: false,
                },
                SpriteShape::Path {
                    d: "m -0.45 0.0 l 0.45 -0.45 l 0.45 0.45".into(),
                    stroke_width: Some(0.12),
                    tone: SpriteTone::Highlight,
                    opacity: 0.8,
                    cut: false,
                },
            ],
        }
    }
}

#[cfg(test)]
#[path = "particle_sprites_tests.rs"]
mod tests;
