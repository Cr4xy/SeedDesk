//! Retained spatial index over immutable glyph geometry; construction and viewport queries belong
//! to the background layout owner.
//! Owns no worker, cache, source, or rasters; returns paint-order glyph indices while LineLayout
//! remains authoritative for carets/selection.
use super::{FaceId, LineLayout};
use std::sync::Arc;

#[derive(Debug)]
struct Bounds {
    glyph: usize,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// An ink rectangle in logical pixels, with y increasing downward. Bounds
/// supplied to the builder are relative to a glyph's positioned origin;
/// query rectangles are relative to the complete line's left and baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// Incrementally collect ink bounds for one immutable line. Retain this on
/// the layout owner and discard it to cancel an unfinished build.
#[derive(Debug)]
pub struct Builder {
    line: Arc<LineLayout>,
    next: usize,
    bounds: Vec<Bounds>,
    height: f32,
}

impl Builder {
    pub fn new(line: Arc<LineLayout>) -> Self {
        Self {
            line,
            next: 0,
            bounds: Vec::new(),
            height: 0.0,
        }
    }

    /// Current bounds-vector allocation, including spare capacity. The shared
    /// source line and the builder value itself are accounted by their owner.
    pub fn retained_bytes(&self) -> usize {
        self.bounds.capacity() * std::mem::size_of::<Bounds>()
    }

    /// Admit at most `permit` glyphs. A caller can yield or cancel between
    /// slices; metrics can be cached by the immutable face/glyph pair and
    /// the owner's exact size/style. Returns true while work remains.
    pub fn advance(
        &mut self,
        permit: usize,
        mut metrics: impl FnMut(FaceId, u16) -> Rect,
    ) -> Result<bool, std::collections::TryReserveError> {
        let end = self.next.saturating_add(permit).min(self.line.glyphs.len());
        self.bounds.try_reserve(end - self.next)?;
        for index in self.next..end {
            let glyph = &self.line.glyphs[index];
            let m = metrics(glyph.face, glyph.glyph);
            if m.width <= 0.0 || m.height <= 0.0 {
                continue;
            }
            let left = glyph.x + m.left;
            let top = glyph.y + m.top;
            let right = left + m.width;
            let bottom = top + m.height;
            let height = bottom - top;
            if [left, top, right, bottom, height]
                .iter()
                .all(|v| v.is_finite())
            {
                self.height = self.height.max(height);
                self.bounds.push(Bounds {
                    glyph: index,
                    left,
                    top,
                    right,
                    bottom,
                });
            }
        }
        self.next = end;
        Ok(end < self.line.glyphs.len())
    }

    /// Sorting happens once on the layout owner, away from paint and input.
    pub fn finish(mut self) -> Option<Arc<GlyphBoundsIndex>> {
        if self.next != self.line.glyphs.len() {
            return None;
        }
        self.bounds
            .sort_unstable_by(|a, b| a.top.total_cmp(&b.top).then(a.glyph.cmp(&b.glyph)));
        Some(Arc::new(GlyphBoundsIndex {
            line: self.line,
            bounds: self.bounds,
            height: self.height,
        }))
    }

    /// Build a HorizontalIndex for a single-baseline line cut only by left/right viewport edges.
    /// Sorting by left edge with running rightmost reach lets queries bisect straight to visible
    /// glyphs instead of scanning all.
    pub fn finish_horizontal(mut self) -> Option<Arc<HorizontalIndex>> {
        if self.next != self.line.glyphs.len() {
            return None;
        }
        self.bounds
            .sort_unstable_by(|a, b| a.left.total_cmp(&b.left).then(a.glyph.cmp(&b.glyph)));
        let mut reach = Vec::new();
        reach.try_reserve_exact(self.bounds.len()).ok()?;
        let mut furthest = f32::NEG_INFINITY;
        reach.extend(self.bounds.iter().map(|b| {
            furthest = furthest.max(b.right);
            furthest
        }));
        Some(Arc::new(HorizontalIndex {
            line: self.line,
            bounds: self.bounds,
            reach,
        }))
    }
}

/// Glyph ink of one horizontal line, ordered by left edge. `reach[i]` is the
/// rightmost edge among the first `i + 1` bounds, so it never decreases.
#[derive(Debug)]
pub struct HorizontalIndex {
    line: Arc<LineLayout>,
    bounds: Vec<Bounds>,
    reach: Vec<f32>,
}

impl HorizontalIndex {
    /// Retained index allocation, excluding the complete line already owned
    /// through its Arc.
    pub fn retained_bytes(&self) -> usize {
        self.bounds.capacity() * std::mem::size_of::<Bounds>()
            + self.reach.capacity() * std::mem::size_of::<f32>()
    }
    pub fn line(&self) -> &Arc<LineLayout> {
        &self.line
    }
    /// Return (paint-order glyph indices reaching [left, right] from line left edge, examined bound
    /// count for work accounting).
    /// Bisects via running reach then scans until left edge passes right, so narrow views of long
    /// lines inspect few glyphs.
    pub fn visible(&self, left: f32, right: f32) -> (Vec<usize>, usize) {
        if !(left.is_finite() && right.is_finite() && left < right) {
            return (Vec::new(), 0);
        }
        let first = self.reach.partition_point(|reach| *reach <= left);
        let end = self.bounds.partition_point(|b| b.left < right);
        let candidates = self.bounds.get(first..end).unwrap_or_default();
        let mut glyphs: Vec<_> = candidates
            .iter()
            .filter(|b| b.right > left)
            .map(|b| b.glyph)
            .collect();
        glyphs.sort_unstable();
        (glyphs, candidates.len())
    }
}

#[derive(Debug)]
pub struct GlyphBoundsIndex {
    line: Arc<LineLayout>,
    bounds: Vec<Bounds>,
    height: f32,
}

impl GlyphBoundsIndex {
    /// Retained index allocation, excluding the complete line already owned
    /// through its Arc and any independent query's result allocation.
    pub fn retained_bytes(&self) -> usize {
        self.bounds.capacity() * std::mem::size_of::<Bounds>()
    }
    pub fn line(&self) -> &Arc<LineLayout> {
        &self.line
    }
    /// Rectangle is relative to the line's left and baseline. A changed view
    /// is prepared by the layout owner, never synchronously by the painter.
    pub fn query(self: &Arc<Self>, rectangle: Rect, margin: f32) -> Query {
        let left = rectangle.left - margin;
        let right = rectangle.left + rectangle.width + margin;
        let top = rectangle.top - margin;
        let bottom = (rectangle.top + rectangle.height) + margin;
        let valid = [
            left,
            top,
            right,
            bottom,
            rectangle.width,
            rectangle.height,
            margin,
        ]
        .iter()
        .all(|n| n.is_finite())
            && rectangle.width > 0.0
            && rectangle.height > 0.0
            && margin >= 0.0;
        let next = if valid {
            self.bounds.partition_point(|b| b.top < top - self.height)
        } else {
            0
        };
        let end = if valid {
            self.bounds.partition_point(|b| b.top < bottom)
        } else {
            0
        };
        Query {
            index: self.clone(),
            rectangle,
            margin,
            next,
            end,
            indices: Vec::new(),
            examined: 0,
        }
    }
}

#[derive(Debug)]
pub struct Query {
    index: Arc<GlyphBoundsIndex>,
    rectangle: Rect,
    margin: f32,
    next: usize,
    end: usize,
    indices: Vec<usize>,
    examined: usize,
}
impl Query {
    /// Current selected-index allocation, including spare capacity. Excludes
    /// the shared original line/index, which the owner accounts separately.
    pub fn retained_bytes(&self) -> usize {
        self.indices.capacity() * std::mem::size_of::<usize>()
    }

    /// Examine at most permit retained bounds, returning true while work
    /// remains. Final sorting also belongs to the background layout owner.
    pub fn advance(&mut self, permit: usize) -> Result<bool, std::collections::TryReserveError> {
        let end = self.next.saturating_add(permit).min(self.end);
        self.indices.try_reserve(end - self.next)?;
        let left = self.rectangle.left - self.margin;
        let right = (self.rectangle.left + self.rectangle.width) + self.margin;
        let top = self.rectangle.top - self.margin;
        for bounds in &self.index.bounds[self.next..end] {
            if bounds.bottom > top && bounds.right > left && bounds.left < right {
                self.indices.push(bounds.glyph);
            }
        }
        self.examined += end - self.next;
        self.next = end;
        Ok(end < self.end)
    }
    /// Cumulative bounds examined, for deterministic work accounting. This
    /// includes rejected candidates and carries no source text.
    pub fn examined(&self) -> usize {
        self.examined
    }
    /// Return original glyph indices in paint order. This is paint metadata,
    /// not a replacement for the source line's clusters, carets or selection.
    pub fn finish(mut self) -> Option<Vec<usize>> {
        if self.next != self.end {
            return None;
        }
        self.indices.sort_unstable();
        Some(self.indices)
    }
}
