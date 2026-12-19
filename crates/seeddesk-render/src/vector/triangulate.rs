//! Parses SVG paths via the scene crate's svgtypes parser (making commands absolute, expanding
//! `S`/`T`, converting `A` arcs to cubics per SVG 1.1 F.6.5/F.6.6) under bundle budgets.
//! Flattens curves within tolerance, ear-clips contours with bridged holes, and extrudes 2.5D/3D
//! meshes with caps, side walls, and optional bevel.

use std::ops::Range;

use anyhow::{ensure, Context, Result};
use seeddesk_scene::{VectorPathCommand, Vertex3D};
use serde::{Deserialize, Serialize};

use super::budgets::{validate_mesh_buffers, AssetDecodeBudgets};

/// The finest flattening tolerance, in path units; finer requests are raised
/// to it so a curve cannot be split into unbounded segments.
pub const MIN_FLATNESS_TOLERANCE: f32 = 0.05;

const MAX_SEGMENTS_PER_CURVE: usize = 1024;

/// Parses SVG path data into absolute move/line/quad/cubic/close commands.
/// Refuses input exceeding `budgets.max_svg_bytes`, `budgets.max_svg_commands`, or non-finite f32
/// coordinates.
pub fn parse_svg_path_data(
    d: &str,
    budgets: &AssetDecodeBudgets,
) -> Result<Vec<VectorPathCommand>> {
    parse_svg_path_data_within(d, budgets, budgets.max_svg_commands)
}

/// Like [`parse_svg_path_data`], capped at `max_commands` (the remaining document budget) and
/// stopping at the first command past it.
/// A single command letter can expand into unbounded implicit repeats, so letter count alone cannot
/// bound work.
pub(super) fn parse_svg_path_data_within(
    d: &str,
    budgets: &AssetDecodeBudgets,
    max_commands: usize,
) -> Result<Vec<VectorPathCommand>> {
    seeddesk_scene::svg_path_commands_bounded(
        d,
        budgets.max_svg_bytes,
        max_commands,
        budgets.max_svg_commands,
    )
    .map_err(anyhow::Error::msg)
}

pub fn command_is_finite(command: VectorPathCommand) -> bool {
    command.is_finite()
}

/// Flattens each subpath of `commands` into a closed contour of points whose
/// distance from the true curve stays within `tolerance` (at least
/// [`MIN_FLATNESS_TOLERANCE`]), refusing paths that need more than
/// `budgets.max_svg_points` points. Contours of fewer than three distinct
/// points are dropped; the closing point is not repeated.
pub fn flatten_vector_commands(
    commands: &[VectorPathCommand],
    tolerance: f32,
    budgets: &AssetDecodeBudgets,
) -> Result<Vec<Vec<[f32; 2]>>> {
    ensure!(
        tolerance.is_finite() && tolerance > 0.0,
        "the flattening tolerance must be a positive number"
    );
    ensure!(
        commands.iter().all(|c| command_is_finite(*c)),
        "the path has a non-finite coordinate"
    );
    let tolerance = tolerance.max(MIN_FLATNESS_TOLERANCE);
    let mut flattener = Flattener {
        contours: Vec::new(),
        current: Vec::new(),
        pen: [0.0, 0.0],
        start: [0.0, 0.0],
        points: 0,
        max_points: budgets.max_svg_points,
    };
    for &command in commands {
        match command {
            VectorPathCommand::MoveTo { x, y } => {
                flattener.finish();
                flattener.pen = [x, y];
                flattener.start = [x, y];
                flattener.push(&[[x, y]])?;
            }
            VectorPathCommand::LineTo { x, y } => {
                flattener.begin_if_needed()?;
                flattener.push(&[[x, y]])?;
                flattener.pen = [x, y];
            }
            VectorPathCommand::QuadTo { x1, y1, x, y } => {
                flattener.begin_if_needed()?;
                let p0 = flattener.pen;
                let (p1, p2) = ([x1, y1], [x, y]);
                let bend = length(second_difference(p0, p1, p2));
                let n = segment_count(0.25 * bend, tolerance);
                let samples: Vec<[f32; 2]> = (1..=n)
                    .map(|i| {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        [
                            u * u * p0[0] + 2.0 * u * t * p1[0] + t * t * p2[0],
                            u * u * p0[1] + 2.0 * u * t * p1[1] + t * t * p2[1],
                        ]
                    })
                    .collect();
                flattener.push(&samples)?;
                flattener.pen = p2;
            }
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                flattener.begin_if_needed()?;
                let p0 = flattener.pen;
                let (p1, p2, p3) = ([x1, y1], [x2, y2], [x, y]);
                let bend = length(second_difference(p0, p1, p2))
                    .max(length(second_difference(p1, p2, p3)));
                let n = segment_count(0.75 * bend, tolerance);
                let samples: Vec<[f32; 2]> = (1..=n)
                    .map(|i| {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                        [
                            a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0],
                            a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1],
                        ]
                    })
                    .collect();
                flattener.push(&samples)?;
                flattener.pen = p3;
            }
            VectorPathCommand::Close => {
                flattener.finish();
                flattener.pen = flattener.start;
            }
        }
    }
    flattener.finish();
    Ok(flattener.contours)
}

struct Flattener {
    contours: Vec<Vec<[f32; 2]>>,
    current: Vec<[f32; 2]>,
    pen: [f32; 2],
    start: [f32; 2],
    points: usize,
    max_points: usize,
}

impl Flattener {
    /// Starts a subpath at the pen when drawing continues after a close.
    fn begin_if_needed(&mut self) -> Result<()> {
        if self.current.is_empty() {
            self.start = self.pen;
            self.push(&[self.pen])?;
        }
        Ok(())
    }

    fn push(&mut self, samples: &[[f32; 2]]) -> Result<()> {
        ensure!(
            self.points.saturating_add(samples.len()) <= self.max_points,
            "the path flattens to more than {} points",
            self.max_points
        );
        self.points += samples.len();
        for &point in samples {
            if self.current.last() != Some(&point) {
                self.current.push(point);
            }
        }
        Ok(())
    }

    fn finish(&mut self) {
        let mut contour = std::mem::take(&mut self.current);
        if contour.len() > 1 && contour.first() == contour.last() {
            contour.pop();
        }
        if contour.len() >= 3 {
            self.contours.push(contour);
        }
    }
}

/// Wang's bound: segments needed so a curve whose scaled second differences
/// reach `bend` stays within `tolerance` of its chords.
fn segment_count(bend: f32, tolerance: f32) -> usize {
    let n = (bend / tolerance).sqrt().ceil();
    if n.is_finite() {
        (n as usize).clamp(1, MAX_SEGMENTS_PER_CURVE)
    } else {
        MAX_SEGMENTS_PER_CURVE
    }
}

fn second_difference(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> [f32; 2] {
    [a[0] - 2.0 * b[0] + c[0], a[1] - 2.0 * b[1] + c[1]]
}

fn length(v: [f32; 2]) -> f32 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

/// Triangles covering a set of contours, filled by the even-odd rule: a
/// contour inside an odd number of others is a hole.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Triangulation2D {
    /// Every kept contour's points, outer contours counter-clockwise (positive
    /// signed area) and holes clockwise.
    pub points: Vec<[f32; 2]>,
    /// The range of `points` each contour occupies, in its oriented order.
    pub contours: Vec<Range<usize>>,
    /// Triangles as indices into `points`, each counter-clockwise.
    pub triangles: Vec<[u32; 3]>,
}

impl Triangulation2D {
    pub fn area(&self) -> f64 {
        self.triangles
            .iter()
            .map(|t| {
                triangle_area(
                    to_f64(self.points[t[0] as usize]),
                    to_f64(self.points[t[1] as usize]),
                    to_f64(self.points[t[2] as usize]),
                )
            })
            .sum()
    }
}

/// Deterministically ear-clips `contours` into one triangle list, detecting holes by nesting parity
/// and merging them via bridge edges.
/// Zero-area contours are dropped, and an error is returned if none remain.
pub fn triangulate_polygon_2d(contours: &[Vec<[f32; 2]>]) -> Result<Triangulation2D> {
    let mut cleaned: Vec<(Vec<[f32; 2]>, f64)> = Vec::new();
    for contour in contours {
        ensure!(
            contour.iter().flatten().all(|v| v.is_finite()),
            "a contour has a non-finite point"
        );
        let mut points: Vec<[f32; 2]> = Vec::with_capacity(contour.len());
        for &point in contour {
            if points.last() != Some(&point) {
                points.push(point);
            }
        }
        while points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        if points.len() < 3 {
            continue;
        }
        let area = signed_area(&points);
        if area.abs() > 1e-9 {
            cleaned.push((points, area));
        }
    }
    ensure!(
        !cleaned.is_empty(),
        "the path encloses no area to triangulate"
    );

    let depths: Vec<usize> = cleaned
        .iter()
        .enumerate()
        .map(|(i, (points, _))| {
            let probe = to_f64(points[0]);
            cleaned
                .iter()
                .enumerate()
                .filter(|(j, (other, _))| *j != i && point_in_polygon(probe, other))
                .count()
        })
        .collect();

    let mut result = Triangulation2D::default();
    for (i, (points, area)) in cleaned.iter().enumerate() {
        let outer = depths[i].is_multiple_of(2);
        let start = result.points.len();
        if (*area > 0.0) == outer {
            result.points.extend_from_slice(points);
        } else {
            result.points.extend(points.iter().rev());
        }
        result.contours.push(start..result.points.len());
    }
    ensure!(
        result.points.len() <= u32::MAX as usize,
        "the path has too many points to index"
    );

    // Each hole belongs to the smallest contour one level out that holds it.
    let mut holes_of: Vec<Vec<usize>> = vec![Vec::new(); cleaned.len()];
    for (i, (points, _)) in cleaned.iter().enumerate() {
        if depths[i] % 2 == 1 {
            let probe = to_f64(points[0]);
            let parent = (0..cleaned.len())
                .filter(|&j| {
                    j != i && depths[j] + 1 == depths[i] && point_in_polygon(probe, &cleaned[j].0)
                })
                .min_by(|&a, &b| cleaned[a].1.abs().total_cmp(&cleaned[b].1.abs()));
            if let Some(parent) = parent {
                holes_of[parent].push(i);
            }
        }
    }

    for (i, holes) in holes_of.iter().enumerate() {
        if depths[i] % 2 == 1 {
            continue;
        }
        let mut ring: Vec<u32> = result.contours[i].clone().map(|p| p as u32).collect();
        let mut holes: Vec<Vec<u32>> = holes
            .iter()
            .map(|&h| result.contours[h].clone().map(|p| p as u32).collect())
            .collect();
        // Bridge the rightmost hole first, so later bridges cannot cross it.
        holes.sort_by(|a, b| {
            let max_x = |hole: &Vec<u32>| {
                hole.iter()
                    .map(|&p| result.points[p as usize][0])
                    .fold(f32::NEG_INFINITY, f32::max)
            };
            max_x(b).total_cmp(&max_x(a))
        });
        for hole in &holes {
            bridge_hole(&result.points, &mut ring, hole);
        }
        ear_clip(&result.points, &ring, &mut result.triangles);
    }
    Ok(result)
}

/// Splices `hole` into `ring` through a bridge from the hole's rightmost
/// point to a ring point it can see (Eberly's hole-merging construction).
fn bridge_hole(points: &[[f32; 2]], ring: &mut Vec<u32>, hole: &[u32]) {
    let at = |index: u32| to_f64(points[index as usize]);
    let (m_pos, &m_index) = hole
        .iter()
        .enumerate()
        .max_by(|a, b| {
            let (pa, pb) = (at(*a.1), at(*b.1));
            pa[0].total_cmp(&pb[0]).then(pb[1].total_cmp(&pa[1]))
        })
        .expect("a hole has points");
    let m = at(m_index);

    // The nearest ring edge the ray from M towards +x meets.
    let mut best: Option<(f64, usize)> = None;
    for i in 0..ring.len() {
        let j = (i + 1) % ring.len();
        let (a, b) = (at(ring[i]), at(ring[j]));
        let straddles = (a[1] <= m[1] && b[1] >= m[1]) || (a[1] >= m[1] && b[1] <= m[1]);
        if !straddles || a[1] == b[1] {
            continue;
        }
        let x = a[0] + (m[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
        if x >= m[0] && best.is_none_or(|(best_x, _)| x < best_x) {
            // A ray through an edge end sees that end; otherwise the
            // candidate is the edge end farther along the ray.
            let candidate = if a[1] == m[1] {
                i
            } else if b[1] == m[1] || b[0] > a[0] {
                j
            } else {
                i
            };
            best = Some((x, candidate));
        }
    }

    let p_pos = match best {
        Some((x, candidate)) => {
            let p = at(ring[candidate]);
            let i = [x, m[1]];
            // A ring point inside triangle M-I-P would hide P; the one making
            // the smallest angle with the ray is visible instead.
            let mut chosen = candidate;
            let mut chosen_key = (f64::INFINITY, f64::INFINITY);
            for (pos, &index) in ring.iter().enumerate() {
                let r = at(index);
                if pos != candidate
                    && r != p
                    && r[0] >= m[0]
                    && point_in_triangle_strict(r, m, i, p)
                {
                    let key = (
                        ((r[1] - m[1]) / (r[0] - m[0]).max(1e-12)).abs(),
                        (r[0] - m[0]).hypot(r[1] - m[1]),
                    );
                    if key < chosen_key {
                        chosen = pos;
                        chosen_key = key;
                    }
                }
            }
            chosen
        }
        // Not held by this ring after all; bridge to the nearest point.
        None => ring
            .iter()
            .enumerate()
            .min_by(|a, b| {
                let (pa, pb) = (at(*a.1), at(*b.1));
                let da = (pa[0] - m[0]).hypot(pa[1] - m[1]);
                let db = (pb[0] - m[0]).hypot(pb[1] - m[1]);
                da.total_cmp(&db)
            })
            .map(|(pos, _)| pos)
            .unwrap_or(0),
    };

    let mut merged = Vec::with_capacity(ring.len() + hole.len() + 2);
    merged.extend_from_slice(&ring[..=p_pos]);
    merged.extend_from_slice(&hole[m_pos..]);
    merged.extend_from_slice(&hole[..=m_pos]);
    merged.push(ring[p_pos]);
    merged.extend_from_slice(&ring[p_pos + 1..]);
    *ring = merged;
}

/// Ear-clips a CCW ring (possibly revisiting bridge points) into `ring.len() - 2` CCW triangles.
/// Relaxes the ear test step by step on self-touching/crossing outlines so clipping always
/// terminates.
fn ear_clip(points: &[[f32; 2]], ring: &[u32], out: &mut Vec<[u32; 3]>) {
    let n = ring.len();
    if n < 3 {
        return;
    }
    let at = |node: usize| to_f64(points[ring[node] as usize]);
    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    let mut remaining = n;
    let mut current = 0;
    let mut misses = 0;
    let mut relax = 0u8;
    while remaining > 3 {
        let (a, b, c) = (prev[current], current, next[current]);
        let (pa, pb, pc) = (at(a), at(b), at(c));
        let turn = cross(sub(pb, pa), sub(pc, pb));
        let convex = match relax {
            0 => turn > 0.0,
            1 | 2 => turn >= 0.0,
            _ => true,
        };
        let mut ear = convex;
        if ear && relax < 2 {
            let mut v = next[c];
            while v != a {
                let pv = at(v);
                if pv != pa && pv != pb && pv != pc && point_in_triangle(pv, pa, pb, pc) {
                    ear = false;
                    break;
                }
                v = next[v];
            }
        }
        if ear {
            out.push([ring[a], ring[b], ring[c]]);
            next[a] = c;
            prev[c] = a;
            remaining -= 1;
            current = c;
            misses = 0;
            relax = 0;
        } else {
            current = c;
            misses += 1;
            if misses >= remaining {
                relax += 1;
                misses = 0;
            }
        }
    }
    out.push([ring[prev[current]], ring[current], ring[next[current]]]);
}

fn to_f64(p: [f32; 2]) -> [f64; 2] {
    [f64::from(p[0]), f64::from(p[1])]
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn triangle_area(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    0.5 * cross(sub(b, a), sub(c, a))
}

/// Signed area by the shoelace formula; positive is counter-clockwise.
pub fn signed_area(points: &[[f32; 2]]) -> f64 {
    let n = points.len();
    (0..n)
        .map(|i| cross(to_f64(points[i]), to_f64(points[(i + 1) % n])))
        .sum::<f64>()
        * 0.5
}

fn point_in_polygon(p: [f64; 2], polygon: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let n = polygon.len();
    for i in 0..n {
        let (a, b) = (to_f64(polygon[i]), to_f64(polygon[(i + 1) % n]));
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// Whether `p` lies inside or on counter-clockwise triangle `a b c`.
fn point_in_triangle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    cross(sub(b, a), sub(p, a)) >= 0.0
        && cross(sub(c, b), sub(p, b)) >= 0.0
        && cross(sub(a, c), sub(p, c)) >= 0.0
}

/// Whether `p` lies strictly inside triangle `a b c` of either orientation.
fn point_in_triangle_strict(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let d1 = cross(sub(b, a), sub(p, a));
    let d2 = cross(sub(c, b), sub(p, b));
    let d3 = cross(sub(a, c), sub(p, c));
    (d1 > 0.0 && d2 > 0.0 && d3 > 0.0) || (d1 < 0.0 && d2 < 0.0 && d3 < 0.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BevelOptions {
    /// How far the front cap is drawn in from the outline, in path units.
    pub inset: f32,
    /// How far the bevel reaches back from the front, at most the depth.
    pub depth: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtrudeOptions {
    /// Extrusion depth along Z, in path units; zero makes a flat card.
    pub depth: f32,
    /// Curve flattening tolerance, in path units.
    pub flatness: f32,
    /// Whether to close the back with a cap facing −Z.
    pub back_cap: bool,
    pub bevel: Option<BevelOptions>,
}

impl Default for ExtrudeOptions {
    fn default() -> Self {
        Self {
            depth: 8.0,
            flatness: 0.25,
            back_cap: true,
            bevel: None,
        }
    }
}

/// A triangle mesh with flat-shaded normals and texture coordinates in
/// `[0, 1]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TriangulatedMesh {
    pub vertices: Vec<Vertex3D>,
    /// Counter-clockwise triangles as seen from the side their normals face.
    pub indices: Vec<u32>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

/// Extrudes a path centered on `z = 0` (front +Z at `depth / 2`, optional back −Z at `−depth / 2`,
/// outward wall normals, optional bevel); checks vertex/index budgets before allocation.
/// Cap UVs span the path bounding box; walls map `u` along each contour and `v` front-to-back.
pub fn extrude_vector_to_mesh3d(
    commands: &[VectorPathCommand],
    options: ExtrudeOptions,
    budgets: &AssetDecodeBudgets,
) -> Result<TriangulatedMesh> {
    ensure!(
        options.depth.is_finite() && options.depth >= 0.0,
        "the extrusion depth must be a finite, non-negative number"
    );
    let bevel = match options.bevel {
        Some(BevelOptions { inset, depth }) => {
            ensure!(
                inset.is_finite() && inset >= 0.0 && depth.is_finite() && depth >= 0.0,
                "the bevel inset and depth must be finite, non-negative numbers"
            );
            let depth = depth.min(options.depth);
            (inset > 0.0 || depth > 0.0).then_some(BevelOptions { inset, depth })
        }
        None => None,
    };
    let contours = flatten_vector_commands(commands, options.flatness, budgets)?;
    let shape = triangulate_polygon_2d(&contours)?;

    let point_count = shape.points.len();
    let triangle_indices = shape.triangles.len() * 3;
    let depth = options.depth;
    let bevel_depth = bevel.map_or(0.0, |b| b.depth);
    let walls = depth - bevel_depth > 0.0;
    let caps = 1 + usize::from(options.back_cap);
    let rings = usize::from(walls) + usize::from(bevel.is_some());
    let vertex_count = point_count
        .checked_mul(caps)
        .and_then(|v| v.checked_add(point_count.checked_mul(4 * rings)?))
        .context("the mesh vertex count overflows")?;
    let index_count = triangle_indices
        .checked_mul(caps)
        .and_then(|v| v.checked_add(point_count.checked_mul(6 * rings)?))
        .context("the mesh index count overflows")?;
    ensure!(
        vertex_count <= budgets.max_mesh_vertices,
        "the mesh would have {vertex_count} vertices, beyond the limit of {}",
        budgets.max_mesh_vertices
    );
    ensure!(
        index_count <= budgets.max_mesh_indices,
        "the mesh would have {index_count} indices, beyond the limit of {}",
        budgets.max_mesh_indices
    );

    let (mut min, mut max) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    for p in &shape.points {
        for axis in 0..2 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    let extent = [(max[0] - min[0]).max(1e-6), (max[1] - min[1]).max(1e-6)];
    let cap_uv = |p: [f32; 2]| {
        [
            ((p[0] - min[0]) / extent[0]).clamp(0.0, 1.0),
            ((p[1] - min[1]) / extent[1]).clamp(0.0, 1.0),
        ]
    };

    let z_front = depth * 0.5;
    let z_back = -depth * 0.5;
    let z_wall_top = z_front - bevel_depth;
    let wall_v = |z: f32| {
        if depth > 0.0 {
            ((z_front - z) / depth).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };

    // Outward unit normals of each edge (point i to its successor) and, for
    // a bevel, the front cap's outline drawn in by the inset.
    let mut edge_normals = vec![[0.0f32; 2]; point_count];
    let mut successor = vec![0usize; point_count];
    for range in &shape.contours {
        let len = range.len();
        for (k, i) in range.clone().enumerate() {
            let j = range.start + (k + 1) % len;
            successor[i] = j;
            let (a, b) = (shape.points[i], shape.points[j]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = (dx * dx + dy * dy).sqrt().max(f32::MIN_POSITIVE);
            edge_normals[i] = [dy / l, -dx / l];
        }
    }
    let front_points: Vec<[f32; 2]> = match bevel {
        Some(BevelOptions { inset, .. }) if inset > 0.0 => {
            let mut inner = shape.points.clone();
            for range in &shape.contours {
                let len = range.len();
                for (k, i) in range.clone().enumerate() {
                    let before = range.start + (k + len - 1) % len;
                    let (n1, n2) = (edge_normals[before], edge_normals[i]);
                    let dot = n1[0] * n2[0] + n1[1] * n2[1];
                    // The miter offset lies `inset` from both edges; sharp
                    // corners are limited so the offset stays near the outline.
                    let scale = inset / (1.0 + dot).max(0.25);
                    inner[i] = [
                        shape.points[i][0] - (n1[0] + n2[0]) * scale,
                        shape.points[i][1] - (n1[1] + n2[1]) * scale,
                    ];
                }
            }
            inner
        }
        _ => shape.points.clone(),
    };

    let mut vertices: Vec<Vertex3D> = Vec::with_capacity(vertex_count);
    let mut indices: Vec<u32> = Vec::with_capacity(index_count);

    for (point, original) in front_points.iter().zip(&shape.points) {
        vertices.push(Vertex3D {
            pos: [point[0], point[1], z_front],
            normal: [0.0, 0.0, 1.0],
            uv: cap_uv(*original),
        });
    }
    for t in &shape.triangles {
        indices.extend_from_slice(t);
    }

    // Back cap, wound the other way so it faces −Z.
    if options.back_cap {
        let base = vertices.len() as u32;
        for point in &shape.points {
            vertices.push(Vertex3D {
                pos: [point[0], point[1], z_back],
                normal: [0.0, 0.0, -1.0],
                uv: cap_uv(*point),
            });
        }
        for t in &shape.triangles {
            indices.extend_from_slice(&[base + t[0], base + t[2], base + t[1]]);
        }
    }

    // `u` along each contour's length, for the walls and the bevel.
    let mut along = vec![[0.0f32; 2]; point_count];
    for range in &shape.contours {
        let mut lengths: Vec<f32> = Vec::with_capacity(range.len());
        let mut total = 0.0f32;
        for i in range.clone() {
            let (a, b) = (shape.points[i], shape.points[successor[i]]);
            lengths.push(total);
            total += ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        }
        let total = total.max(f32::MIN_POSITIVE);
        for (k, i) in range.clone().enumerate() {
            let u0 = lengths[k] / total;
            let u1 = lengths.get(k + 1).map_or(1.0, |l| l / total);
            along[i] = [u0.clamp(0.0, 1.0), u1.clamp(0.0, 1.0)];
        }
    }

    let mut quad = |vertices: &mut Vec<Vertex3D>, corners: [([f32; 3], [f32; 2]); 4], normal| {
        let base = vertices.len() as u32;
        for (pos, uv) in corners {
            vertices.push(Vertex3D { pos, normal, uv });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };

    if walls {
        for i in 0..point_count {
            let (a, b) = (shape.points[i], shape.points[successor[i]]);
            let n = edge_normals[i];
            let [u0, u1] = along[i];
            quad(
                &mut vertices,
                [
                    ([a[0], a[1], z_back], [u0, wall_v(z_back)]),
                    ([b[0], b[1], z_back], [u1, wall_v(z_back)]),
                    ([b[0], b[1], z_wall_top], [u1, wall_v(z_wall_top)]),
                    ([a[0], a[1], z_wall_top], [u0, wall_v(z_wall_top)]),
                ],
                [n[0], n[1], 0.0],
            );
        }
    }

    if let Some(BevelOptions { inset, depth: bd }) = bevel {
        for i in 0..point_count {
            let j = successor[i];
            let (a, b) = (shape.points[i], shape.points[j]);
            let (ai, bi) = (front_points[i], front_points[j]);
            let n = edge_normals[i];
            // Perpendicular to the edge and to the slant from the outline at
            // the wall top up to the drawn-in outline at the front.
            let raw = [n[0] * bd, n[1] * bd, inset];
            let l = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2]).sqrt();
            let normal = [raw[0] / l, raw[1] / l, raw[2] / l];
            let [u0, u1] = along[i];
            quad(
                &mut vertices,
                [
                    ([a[0], a[1], z_wall_top], [u0, wall_v(z_wall_top)]),
                    ([b[0], b[1], z_wall_top], [u1, wall_v(z_wall_top)]),
                    ([bi[0], bi[1], z_front], [u1, 0.0]),
                    ([ai[0], ai[1], z_front], [u0, 0.0]),
                ],
                normal,
            );
        }
    }

    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];
    for v in &vertices {
        for axis in 0..3 {
            bounds_min[axis] = bounds_min[axis].min(v.pos[axis]);
            bounds_max[axis] = bounds_max[axis].max(v.pos[axis]);
        }
    }
    validate_mesh_buffers(&vertices, &indices, budgets)?;
    Ok(TriangulatedMesh {
        vertices,
        indices,
        bounds_min,
        bounds_max,
    })
}
