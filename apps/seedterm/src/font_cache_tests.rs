//! Cache lifetime checks use explicit paint boundaries and allocation sizes,
//! without clocks, a display server or an exhaustion workload.

use super::{
    CachedGlyph, Code, Face, Fonts, Glyph, GlyphKey, Metrics, Weight, RECENT_COVERAGE_BYTES,
    RECENT_GLYPHS,
};
use seeddesk_ui::appearance::theme::Face as ThemeFace;
use seeddesk_ui::appearance::MonospaceFont;

/// Supply masks with controlled spare capacity to exercise the retention
/// policy independently of the rasterizer's allocation strategy.
fn remember(fonts: &mut Fonts, character: char, capacity: usize) -> GlyphKey {
    let key = GlyphKey {
        code: Code::chosen(),
        face: Face::plain(24),
        character,
    };
    let mut coverage = Vec::with_capacity(capacity);
    if capacity > 0 {
        coverage.push(255);
    }
    fonts.coverage_bytes += coverage.capacity();
    assert!(fonts
        .glyphs
        .insert(
            key,
            CachedGlyph {
                glyph: Glyph {
                    metrics: Metrics::default(),
                    coverage,
                    color: None,
                },
                demand: fonts.demand,
                owner: fonts.paint_owner,
            },
        )
        .is_none());
    key
}

fn assert_accounted(fonts: &Fonts) {
    assert_eq!(
        fonts.coverage_bytes,
        fonts
            .glyphs
            .values()
            .map(|entry| entry.glyph.allocated_bytes())
            .sum::<usize>()
    );
}

#[test]
fn visible_masks_stay_warm_even_above_the_recent_capacity_budget() {
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(1), 24);
    let visible = remember(&mut fonts, 'A', RECENT_COVERAGE_BYTES + 1);
    fonts.end_paint();
    assert!(fonts.glyphs.contains_key(&visible));
    assert!(fonts.coverage_bytes > RECENT_COVERAGE_BYTES);
    assert_accounted(&fonts);

    fonts.begin_paint(Some(1), 24);
    fonts.end_paint();
    assert!(
        fonts.glyphs.is_empty(),
        "the old frame no longer pins its mask"
    );
    assert_accounted(&fonts);
}

#[test]
fn recent_masks_use_allocation_capacity_and_evict_oldest_demand_first() {
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(1), 24);
    let older = remember(&mut fonts, 'A', RECENT_COVERAGE_BYTES / 2 + 1);
    fonts.end_paint();
    fonts.begin_paint(Some(1), 24);
    let newer = remember(&mut fonts, 'B', RECENT_COVERAGE_BYTES / 2 + 1);
    fonts.end_paint();
    assert_eq!(fonts.glyphs.len(), 2, "the visible mask has its own budget");
    assert_eq!(fonts.glyphs[&older].glyph.coverage.len(), 1);

    fonts.begin_paint(Some(1), 24);
    fonts.end_paint();
    assert!(!fonts.glyphs.contains_key(&older));
    assert!(fonts.glyphs.contains_key(&newer));
    assert!(fonts.coverage_bytes <= RECENT_COVERAGE_BYTES);
    assert_accounted(&fonts);
}

#[test]
fn zero_capacity_recent_masks_are_bounded_by_count() {
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(1), 24);
    for offset in 0..=RECENT_GLYPHS {
        let character = char::from_u32(0x4e00 + u32::try_from(offset).unwrap()).unwrap();
        remember(&mut fonts, character, 0);
    }
    fonts.end_paint();
    assert_eq!(
        fonts.glyphs.len(),
        RECENT_GLYPHS + 1,
        "all visible keys stay"
    );
    fonts.begin_paint(Some(1), 24);
    fonts.end_paint();
    assert_eq!(fonts.glyphs.len(), RECENT_GLYPHS);
    assert_accounted(&fonts);
}

#[test]
fn removing_a_tab_drops_its_masks_but_preserves_shared_surviving_demand() {
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(10), 24);
    fonts.glyph(Face::plain(24), '中');
    fonts.glyph(Face::plain(24), 'A');
    fonts.end_paint();
    fonts.begin_paint(Some(20), 24);
    fonts.glyph(Face::plain(24), 'A');
    fonts.glyph(Face::plain(24), 'B');
    fonts.end_paint();
    fonts.reconcile_tabs([20]);
    assert_eq!(fonts.glyphs.len(), 2);
    assert!(fonts.glyphs.keys().all(|key| key.character != '中'));
    assert!(fonts.glyphs.values().all(|entry| entry.owner == Some(20)));
    assert_accounted(&fonts);
    fonts.reconcile_tabs([]);
    assert!(fonts.glyphs.is_empty());
    assert!(fonts.glyphs.capacity() <= 64);
    assert_accounted(&fonts);
}

#[test]
fn zoom_and_code_face_changes_retire_masks_and_cell_measurements() {
    let _original = super::tests::coding_in(ThemeFace::Original, MonospaceFont::Regular);
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(1), 48);
    fonts.glyph(Face::plain(48), '中');
    fonts.end_paint();
    assert!(!fonts.cells.is_empty());
    fonts.retire_typography(14);
    assert!(fonts.glyphs.is_empty());
    assert!(fonts.cells.is_empty());
    assert_accounted(&fonts);

    fonts.begin_paint(Some(1), 14);
    fonts.glyph(Face::plain(14), '中');
    fonts.end_paint();
    let _theme = super::tests::coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Regular);
    fonts.retire_typography(14);
    assert!(fonts.glyphs.is_empty());
    assert!(fonts.cells.is_empty());
    assert_accounted(&fonts);
}

#[test]
fn paint_demand_uses_normalized_keys_and_tracks_combining_ink() {
    let mut fonts = Fonts::load().unwrap();
    let mut pixels = vec![0; 100 * 60 * 4];
    let mut canvas = crate::paint::canvas(&mut pixels, 100, 60);
    fonts.begin_paint(Some(1), 24);
    fonts.draw(&mut canvas, 0, 30, Face::plain(24), '\u{10ffff}', u32::MAX);
    fonts.draw(&mut canvas, 20, 30, Face::plain(24), '\u{10fffe}', u32::MAX);
    let replacement = fonts.glyphs.keys().next().copied().unwrap();
    assert_eq!(
        fonts.glyphs.len(),
        1,
        "missing scalars share one replacement"
    );
    let mut screen = crate::screen::Screen::new(2, 1);
    screen.feed("a\u{301}".as_bytes());
    fonts.marks(
        &mut canvas,
        40,
        30,
        Face::plain(24),
        &screen.line(0).unwrap().cluster(0),
        u32::MAX,
    );
    fonts.end_paint();
    assert!(fonts.glyphs.keys().any(|key| key.character == '\u{301}'));
    assert!(fonts
        .glyphs
        .values()
        .all(|entry| entry.demand == fonts.demand));
    fonts.begin_paint(Some(2), 24);
    fonts.glyph(Face::plain(24), '\u{10fffe}');
    fonts.end_paint();
    assert_eq!(fonts.glyphs[&replacement].owner, Some(2));
    fonts.reconcile_tabs([2]);
    assert_eq!(fonts.glyphs.len(), 1);
    assert_accounted(&fonts);
}

#[test]
fn evicted_glyphs_rasterize_again_with_identical_coverage_and_styles() {
    let mut fonts = Fonts::load().unwrap();
    for weight in [Weight::Regular, Weight::Bold] {
        for italic in [false, true] {
            let face = Face {
                size: 24,
                weight,
                italic,
            };
            for character in ['H', '中', '\u{f0001}', '\u{301}', '\u{10ffff}'] {
                fonts.begin_paint(Some(1), 24);
                let before = fonts.glyph(face, character);
                let metrics = before.metrics;
                let coverage = before.coverage.clone();
                fonts.end_paint();
                fonts.reconcile_tabs([]);
                assert!(fonts.glyphs.is_empty());
                fonts.begin_paint(Some(2), 24);
                let after = fonts.glyph(face, character);
                assert_eq!(after.coverage, coverage);
                assert_eq!(after.metrics, metrics);
                fonts.end_paint();
                fonts.reconcile_tabs([]);
                assert_accounted(&fonts);
            }
        }
    }
}

#[test]
fn recycled_demand_stamps_do_not_pin_ancient_masks() {
    let mut fonts = Fonts::load().unwrap();
    fonts.begin_paint(Some(1), 24);
    remember(&mut fonts, 'A', 50);
    fonts.end_paint();
    fonts.demand = u64::MAX;
    fonts.begin_paint(Some(1), 24);
    assert!(fonts.glyphs.is_empty());
    assert_eq!(fonts.demand, 1);
    assert_accounted(&fonts);
}
