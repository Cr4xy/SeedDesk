//! Source-coordinate proposals. Text is never used as a duplicate key.

use rten_imageproc::{min_area_rect, BoundingRect, PointF, RotatedRect, Vec2};

pub(super) const CORE: u32 = 2048;
pub(super) const HALO: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// A lazy iterator: even an extremely long source does not allocate a tile list.
pub(super) fn windows(width: u32, height: u32) -> impl Iterator<Item = Window> {
    (0..height).step_by(CORE as usize).flat_map(move |top| {
        (0..width).step_by(CORE as usize).map(move |left| {
            let x = left.saturating_sub(HALO);
            let y = top.saturating_sub(HALO);
            let right = left.saturating_add(CORE).saturating_add(HALO).min(width);
            let bottom = top.saturating_add(CORE).saturating_add(HALO).min(height);
            Window {
                left: x,
                top: y,
                width: right - x,
                height: bottom - y,
            }
        })
    })
}

#[derive(Clone, Copy)]
pub(super) struct Proposal {
    pub rect: RotatedRect,
    pub clipped: bool,
    pub overview: bool,
}

/// Non-uniform overview scaling transforms all four vertices, then finds the
/// enclosing oriented rectangle. A rotated word cannot just scale its width.
pub(super) fn transformed(rect: RotatedRect, sx: f32, sy: f32, x: f32, y: f32) -> RotatedRect {
    let points = rect
        .corners()
        .map(|p| PointF::from_yx(p.y * sy + y, p.x * sx + x));
    min_area_rect(&points)
        .unwrap_or(rect)
        .orient_towards(Vec2::from_yx(1., 0.))
}

pub(super) fn local_proposal(
    rect: RotatedRect,
    window: Window,
    width: u32,
    height: u32,
) -> Proposal {
    let b = rect.bounding_rect();
    let left = window.left > 0 && b.left() <= 2.;
    let top = window.top > 0 && b.top() <= 2.;
    let right = window.left + window.width < width && b.right() >= window.width as f32 - 2.;
    let bottom = window.top + window.height < height && b.bottom() >= window.height as f32 - 2.;
    let clipped = left || top || right || bottom;
    let global = transformed(rect, 1., 1., window.left as f32, window.top as f32);
    // Expand clipped edges by one halo so truncated detector boxes cover the actual word before
    // deduplication.
    let rect = if clipped {
        // Enclose the original oriented rectangle and its translations toward
        // clipped page axes, retaining its orientation for deduplication.
        let horizontal = (u32::from(left) + u32::from(right)) as f32 * HALO as f32;
        let vertical = (u32::from(top) + u32::from(bottom)) as f32 * HALO as f32;
        let up = global.up_axis();
        let side = up.perpendicular();
        RotatedRect::new(
            PointF::from_yx(
                global.center().y + (i32::from(bottom) - i32::from(top)) as f32 * HALO as f32 / 2.,
                global.center().x + (i32::from(right) - i32::from(left)) as f32 * HALO as f32 / 2.,
            ),
            up,
            global.width() + side.x.abs() * horizontal + side.y.abs() * vertical,
            global.height() + up.x.abs() * horizontal + up.y.abs() * vertical,
        )
    } else {
        global
    };
    Proposal {
        rect,
        clipped,
        overview: false,
    }
}

fn overlap(a: RotatedRect, b: RotatedRect) -> (f32, f32) {
    let a = a.bounding_rect();
    let b = b.bounding_rect();
    let intersection = (a.right().min(b.right()) - a.left().max(b.left())).max(0.)
        * (a.bottom().min(b.bottom()) - a.top().max(b.top())).max(0.);
    let aa = a.width() * a.height();
    let ba = b.width() * b.height();
    (
        intersection / aa.min(ba).max(1.),
        aa.min(ba) / aa.max(ba).max(1.),
    )
}

fn same_direction(a: RotatedRect, b: RotatedRect) -> bool {
    a.up_axis().dot(b.up_axis()).abs() > 0.94
}

/// Prefer fine, complete detections over coarse overview and clipped copies.
/// Keep disconnected repeated words, whatever their recognized strings may be.
pub(super) fn merged(mut proposals: Vec<Proposal>) -> Vec<RotatedRect> {
    proposals.retain(|p| {
        let b = p.rect.bounding_rect();
        [b.top(), b.left(), b.bottom(), b.right(), p.rect.area()]
            .iter()
            .all(|v| v.is_finite())
            && b.width() >= 1.
            && b.height() >= 1.
    });
    proposals.sort_by(|a, b| {
        (a.overview, a.clipped)
            .cmp(&(b.overview, b.clipped))
            .then_with(|| b.rect.area().total_cmp(&a.rect.area()))
            .then_with(|| a.rect.center().y.total_cmp(&b.rect.center().y))
            .then_with(|| a.rect.center().x.total_cmp(&b.rect.center().x))
    });
    let mut kept: Vec<Proposal> = Vec::new();
    for mut candidate in proposals {
        let mut duplicate = false;
        let mut index = 0;
        while index < kept.len() {
            let old = kept[index];
            let (coverage, ratio) = overlap(candidate.rect, old.rect);
            let cb = candidate.rect.bounding_rect();
            let ob = old.rect.bounding_rect();
            let vertical_overlap = (cb.bottom().min(ob.bottom()) - cb.top().max(ob.top())).max(0.)
                / cb.height().min(ob.height()).max(1.);
            if same_direction(candidate.rect, old.rect)
                && candidate.clipped
                && old.clipped
                && coverage > 0.05
                && vertical_overlap >= 0.7
            {
                let points = [candidate.rect.corners(), old.rect.corners()].concat();
                candidate.rect = min_area_rect(&points)
                    .unwrap_or(candidate.rect)
                    .orient_towards(Vec2::from_yx(1., 0.));
                kept.remove(index);
                index = 0;
                continue;
            }
            if coverage >= 0.7
                && same_direction(candidate.rect, old.rect)
                && (candidate.overview || ratio >= 0.55 || (candidate.clipped && !old.clipped))
            {
                duplicate = true;
                break;
            }
            index += 1;
        }
        if !duplicate {
            kept.push(candidate);
        }
    }
    kept.into_iter().map(|p| p.rect).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rten_imageproc::RectF;

    fn proposal(x: f32, width: f32, clipped: bool, overview: bool) -> Proposal {
        Proposal {
            rect: RotatedRect::from_rect(RectF::from_tlhw(20., x, 30., width)),
            clipped,
            overview,
        }
    }

    #[test]
    fn cores_cover_the_source_with_bounded_halos_even_at_u32_edges() {
        let ws = windows(5000, 4100).collect::<Vec<_>>();
        assert_eq!(ws.len(), 9);
        assert_eq!(
            ws[0],
            Window {
                left: 0,
                top: 0,
                width: 2112,
                height: 2112
            }
        );
        assert!(ws.iter().all(|w| w.width <= 2176 && w.height <= 2176));
        assert_eq!(ws.last().unwrap().left + ws.last().unwrap().width, 5000);
        let last = windows(u32::MAX, 1).last().unwrap();
        assert_eq!(last.left + last.width, u32::MAX);
    }

    #[test]
    fn seam_proposals_expand_only_at_internal_tile_edges() {
        let tile = Window {
            left: 1984,
            top: 0,
            width: 2176,
            height: 800,
        };
        let word = RotatedRect::from_rect(RectF::from_tlhw(20., 0., 30., 100.));
        let p = local_proposal(word, tile, 5000, 800);
        assert!(p.clipped);
        assert_eq!(p.rect.bounding_rect().left(), 1920.);
        assert!(!local_proposal(word, Window { left: 0, ..tile }, 5000, 800).clipped);
    }

    #[test]
    fn merging_uses_geometry_and_preserves_identical_words_at_distinct_places() {
        let words = merged(vec![
            proposal(10., 100., false, false),
            proposal(12., 98., false, false),
            proposal(10., 110., false, true),
            proposal(400., 100., false, false),
        ]);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].bounding_rect().left(), 10.);
        assert_eq!(words[1].bounding_rect().left(), 400.);
    }

    #[test]
    fn clipped_pieces_join_and_a_complete_proposal_wins_over_a_fragment() {
        let assert_bounds = |rect: RotatedRect, expected: RectF| {
            let actual = rect.bounding_rect();
            // The minimum-area fit normalizes floating-point axes. Its
            // enclosure may differ by a fraction of a source pixel.
            for (actual, expected) in [
                (actual.left(), expected.left()),
                (actual.top(), expected.top()),
                (actual.right(), expected.right()),
                (actual.bottom(), expected.bottom()),
            ] {
                assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
            }
        };
        let words = merged(vec![
            proposal(0., 100., true, false),
            proposal(60., 200., true, false),
        ]);
        assert_eq!(words.len(), 1);
        assert_bounds(words[0], RectF::from_tlhw(20., 0., 30., 260.));
        let words = merged(vec![
            proposal(0., 200., false, false),
            proposal(10., 80., true, false),
        ]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].width(), 200.);
        let words = merged(vec![
            proposal(0., 100., true, false),
            proposal(20., 200., true, false),
        ]);
        assert_eq!(words.len(), 1);
        assert_bounds(words[0], RectF::from_tlhw(20., 0., 30., 220.));
    }

    #[test]
    fn global_layout_orders_words_from_different_tiles_together() {
        let rect = |y, x| RotatedRect::from_rect(RectF::from_tlhw(y, x, 30., 60.));
        let words = [
            rect(100., 2100.),
            rect(20., 2100.),
            rect(100., 2000.),
            rect(20., 2000.),
        ];
        let lines = super::super::layout::lines(&words);
        assert_eq!(lines.len(), 2);
        let centers = lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|r| {
                        let p = r.center();
                        (p.y as i32, p.x as i32)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            centers,
            vec![vec![(35, 2030), (35, 2130)], vec![(115, 2030), (115, 2130)]]
        );
    }

    #[test]
    fn overview_transform_maps_all_vertices_back_to_source_coordinates() {
        let r = proposal(10., 100., false, false).rect;
        let r = transformed(r, 3., 2., 50., 70.);
        assert_eq!(r.bounding_rect(), RectF::from_tlhw(110., 80., 60., 300.));
    }

    #[test]
    fn a_rotated_seam_fragment_keeps_its_direction_and_deduplicates() {
        let word = RotatedRect::new(
            PointF::from_yx(100., 10.),
            Vec2::from_yx(0.8660254, 0.5),
            160.,
            30.,
        );
        let window = Window {
            left: 1984,
            top: 0,
            width: 2176,
            height: 800,
        };
        let fragment = local_proposal(word, window, 5000, 800);
        let complete = Proposal {
            rect: transformed(word, 1., 1., 1984., 0.),
            clipped: false,
            overview: false,
        };
        assert!(fragment.clipped);
        assert!(fragment.rect.up_axis().dot(complete.rect.up_axis()).abs() > 0.999);
        let words = merged(vec![fragment, complete]);
        assert_eq!(words.len(), 1);
        assert!((words[0].width() - complete.rect.width()).abs() < 0.001);
    }
}
