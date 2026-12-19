//! Computes whether the pointer companion (Keimling) is active and its shoulder seat; disabled
//! under high contrast, disabled effects/motion, lock screen, or credential prompts, while the
//! broker renders it.
use super::*;
use seeddesk_core::desktop_protocol::{CursorCompanion, SCENE_UNITS_PER_PIXEL};

pub(super) fn cursor_companion(
    state: &DesktopState,
    spans: &[CursorSpan],
    worn: Option<PointerCursor>,
) -> Option<CursorCompanion> {
    let choice = seeddesk_ui::appearance::pointer_companion();
    if !choice.enabled || !pointer_decoration_moves(state) {
        return None;
    }
    Some(CursorCompanion {
        size_percent: choice.size.percent(),
        // Only a pointer aimed by its tip has a shoulder to sit on: the same
        // pointers that swing.
        seat: worn.filter(|worn| swings(*worn)).and_then(|_| seat(spans)),
    })
}

/// Where on a pointer drawn as `spans` the creature sits: on its shoulder,
/// the top of its rightmost reach, a pixel in and a pixel up so its bottom
/// rests on the edge rather than beside it.
fn seat(spans: &[CursorSpan]) -> Option<[i32; 2]> {
    let solid = spans.iter().filter(|span| span.rgba[3] >= 128);
    let right = solid
        .clone()
        .map(|span| span.dx.saturating_add(span.width))
        .max()?;
    let top = solid
        .filter(|span| span.dx.saturating_add(span.width) >= right - SCENE_UNITS_PER_PIXEL)
        .map(|span| span.dy)
        .min()?;
    Some([
        right - 2 * SCENE_UNITS_PER_PIXEL,
        top - SCENE_UNITS_PER_PIXEL,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arrow_is_sat_on_at_its_shoulder() {
        let pixel = f64::from(SCENE_UNITS_PER_PIXEL);
        for scale_percent in [100, 150, 200] {
            let arrow = cursor_art(PointerCursor::Default, scale_percent, 0);
            let [x, y] = seat(&arrow).expect("the arrow has a shoulder");
            let (x, y) = (f64::from(x) / pixel, f64::from(y) / pixel);
            assert!((10.5..=13.5).contains(&x), "{x} at {scale_percent}");
            assert!((8.5..=12.0).contains(&y), "{y} at {scale_percent}");
        }
        assert_eq!(seat(&[]), None);
    }
}
