use super::{Font, GlyphMetrics};
use seeddesk_ui::appearance::theme::FaceKey;
use seeddesk_ui::text_layout::FaceId;
use std::{
    collections::BTreeMap,
    sync::{Arc, MutexGuard},
};

// Bound both coverage and metadata: spaces and missing characters can have
// empty bitmaps. The cache belongs to one immutable Font, not to a chat, so
// every row and conversation can reuse the same glyphs.
const MAX_GLYPH_BYTES: usize = 4 * 1024 * 1024;
const MAX_GLYPHS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum GlyphFace {
    #[cfg(test)]
    Text,
    /// Built-in/system face rasterized independently of theme bundles.
    BuiltIn(u64),
    /// Verified theme-bundled face, kept strictly disjoint from built-in and
    /// `TrustedSurface` lookups even under a hypothetical `FaceId` collision.
    Bundled(u64),
    /// A face a theme or the person sets text in other than the ordinary one.
    #[cfg(test)]
    Emoji,
    #[cfg(test)]
    Cjk,
}

type GlyphKey = (GlyphFace, u16, u32);
#[cfg(test)]
type GlyphRaster = (GlyphMetrics, Arc<[u8]>);
/// A colour glyph's own premultiplied RGBA beside its coverage.
pub(super) type GlyphColor = Option<Arc<[u8]>>;

#[derive(Default)]
pub(super) struct GlyphRasters {
    entries: BTreeMap<GlyphKey, (GlyphMetrics, Arc<[u8]>, GlyphColor)>,
    bytes: usize,
}

impl GlyphRasters {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(super) fn get_or_rasterize(
        &mut self,
        key: GlyphKey,
        rasterize: impl FnOnce() -> (GlyphMetrics, Vec<u8>),
    ) -> GlyphRaster {
        let (metrics, bitmap, _) = self.get_or_rasterize_colored(key, || {
            let (metrics, bitmap) = rasterize();
            (metrics, bitmap, None)
        });
        (metrics, bitmap)
    }

    pub(super) fn get_or_rasterize_colored(
        &mut self,
        key: GlyphKey,
        rasterize: impl FnOnce() -> (GlyphMetrics, Vec<u8>, Option<Vec<u8>>),
    ) -> (GlyphMetrics, Arc<[u8]>, GlyphColor) {
        if let Some(raster) = self.entries.get(&key) {
            return raster.clone();
        }
        let (metrics, bitmap, color) = rasterize();
        let bitmap: Arc<[u8]> = bitmap.into();
        let color: GlyphColor = color.map(Into::into);
        let bytes = bitmap.len() + color.as_ref().map_or(0, |color| color.len());
        if bytes <= MAX_GLYPH_BYTES {
            // Refresh the bounded working set as a unit; the current view
            // repopulates it. A single oversized glyph must not evict it.
            if self.entries.len() >= MAX_GLYPHS || self.bytes + bytes > MAX_GLYPH_BYTES {
                self.entries.clear();
                self.bytes = 0;
            }
            self.bytes += bytes;
            self.entries
                .insert(key, (metrics, bitmap.clone(), color.clone()));
        }
        (metrics, bitmap, color)
    }
}

/// What a [`Font`] has measured, in unquantized sizes. A metric is a pure
/// function of its face, its glyph or character and its size, so nothing here
/// is ever out of date: a face the theme or the person changes is another key.
#[derive(Default)]
pub(super) struct Metrics {
    /// Keyed by `(bundled, face_id, glyph, size_bits)` so bundled theme faces
    /// can never satisfy built-in / `TrustedSurface` metric lookups.
    indexed: BTreeMap<(bool, u64, u16, u32), GlyphMetrics>,
    /// By the face chosen before the font's own (including any verified bundle
    /// font), which decides with it and the fixed fallbacks which face sets the
    /// character.
    characters: BTreeMap<(FaceKey, char, u32), GlyphMetrics>,
    lines: BTreeMap<u32, (f32, f32)>,
}

fn get_or_measure<K: Ord, M: Copy>(
    entries: &mut BTreeMap<K, M>,
    key: K,
    measure: impl FnOnce() -> M,
) -> M {
    if let Some(metric) = entries.get(&key) {
        return *metric;
    }
    let metric = measure();
    if entries.len() >= MAX_GLYPHS {
        entries.clear();
    }
    entries.insert(key, metric);
    metric
}

pub(super) struct Run<'f> {
    font: &'f Font,
    size: f32,
    chosen: Option<FaceKey>,
    held: MutexGuard<'f, Metrics>,
}

impl<'f> Run<'f> {
    pub(super) fn new(font: &'f Font, size: f32) -> Self {
        Self {
            font,
            size,
            chosen: None,
            held: font
                .metrics
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        }
    }

    pub(super) fn indexed(&mut self, face: FaceId, glyph: u16) -> GlyphMetrics {
        let (font, size) = (self.font, self.size);
        let bundled = font.resolve_bundled_face(face);
        get_or_measure(
            &mut self.held.indexed,
            (bundled.is_some(), face.0, glyph, size.to_bits()),
            || font.measure_indexed_resolved(face, bundled.as_ref(), glyph, size),
        )
    }

    pub(super) fn character(&mut self, character: char) -> GlyphMetrics {
        let (font, size) = (self.font, self.size);
        let chosen = *self.chosen.get_or_insert_with(|| font.chosen_face_key());
        get_or_measure(
            &mut self.held.characters,
            (chosen, character, size.to_bits()),
            || {
                let (face, glyph) = font.glyph_id(character);
                let bundled = font.resolve_bundled_face(face);
                font.measure_indexed_resolved(face, bundled.as_ref(), glyph, size)
            },
        )
    }

    pub(super) fn line(&mut self) -> (f32, f32) {
        let (font, size) = (self.font, self.size);
        get_or_measure(&mut self.held.lines, size.to_bits(), || {
            font.measure_line(size)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_font;

    #[test]
    fn glyph_cache_reuses_exact_coverage_at_each_device_size_and_face() {
        let font = test_font();
        for character in "Aé 🎨你好東京とうきょう\u{10ffff}".chars() {
            for size in [11.0, 14.0, 17.5, 28.0, 28.000002] {
                let (face, glyph) = font.glyph(character);
                let mask = seeddesk_ui::text_layout::raster::rasterize(&face, glyph, size)
                    .expect("valid bounded glyph");
                let expected_metrics = font.indexed_metrics(face.id, glyph, size);
                let expected_bitmap = mask.mask;
                let (metrics, bitmap) = font.rasterize(character, size);
                assert_eq!(metrics, expected_metrics);
                assert_eq!(&*bitmap, expected_bitmap);
                let (_, again) = font.rasterize(character, size);
                assert!(
                    Arc::ptr_eq(&bitmap, &again),
                    "a redraw rerasterized {character} at {size}"
                );
            }
        }
        let (_, original) = font.rasterize('A', 28.0);
        let (_, fractional) = font.rasterize('A', 28.000002);
        assert!(
            !Arc::ptr_eq(&original, &fractional),
            "device sizes must not be quantized"
        );
        let other_font = test_font();
        let (_, other) = other_font.rasterize('A', 28.0);
        assert!(
            !Arc::ptr_eq(&original, &other),
            "font instances own independent caches"
        );
    }

    /// The sizes the metrics tests ask about, two of them a bit apart.
    const SIZES: [f32; 5] = [11.0, 14.0, 17.5, 28.0, 28.000002];

    #[test]
    fn metrics_are_exactly_what_the_face_answers_under_every_chosen_face() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot};

        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let font = test_font();
        // Original comes back last, when every entry it needs is cached
        // beside those of the faces chosen since.
        for face in [
            InterfaceFont::Original,
            InterfaceFont::Serif,
            InterfaceFont::Original,
        ] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.interface_font = face;
            appearance::adopt(snapshot);
            for drawn in [&font, font.heading(), font.code()] {
                for size in SIZES {
                    for _ in 0..2 {
                        assert_eq!(drawn.line_metrics(size), drawn.measure_line(size));
                        for character in "Aé 🎨你好東京とうきょう\u{10ffff}".chars() {
                            let (set_in, glyph) = drawn.glyph(character);
                            let measured = drawn.measure_indexed(set_in.id, glyph, size);
                            assert_eq!(
                                drawn.metrics(character, size),
                                measured,
                                "{character} at {size} in {face:?}"
                            );
                            assert_eq!(drawn.indexed_metrics(set_in.id, glyph, size), measured);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn metrics_are_kept_per_font_at_unquantized_sizes() {
        let font = test_font();
        let other = test_font();
        let (face, glyph) = font.glyph('A');
        for size in SIZES {
            font.indexed_metrics(face.id, glyph, size);
            font.metrics('A', size);
            font.line_metrics(size);
        }
        let counts = |font: &Font| {
            let held = font.metrics.lock().unwrap();
            (held.indexed.len(), held.characters.len(), held.lines.len())
        };
        assert_eq!(counts(&font), (SIZES.len(), SIZES.len(), SIZES.len()));
        for independent in [&other, font.heading(), font.code()] {
            assert_eq!(counts(independent), (0, 0, 0));
        }
    }

    #[test]
    fn metrics_are_bounded_and_remeasured_exactly_once_dropped() {
        let mut entries = BTreeMap::new();
        for key in 0..MAX_GLYPHS {
            assert_eq!(get_or_measure(&mut entries, key, || key), key);
        }
        assert_eq!(entries.len(), MAX_GLYPHS);
        assert_eq!(
            get_or_measure(&mut entries, 0, || panic!("measured a kept metric")),
            0
        );
        assert_eq!(get_or_measure(&mut entries, MAX_GLYPHS, || 7), 7);
        assert_eq!(entries.len(), 1, "a full cache is refreshed as a unit");
        assert_eq!(get_or_measure(&mut entries, 0, || 9), 9);

        let font = test_font();
        let (face, _) = font.glyph('A');
        for glyph in 0..=MAX_GLYPHS as u16 {
            let metrics = font.indexed_metrics(face.id, glyph, 14.0);
            assert_eq!(metrics, font.measure_indexed(face.id, glyph, 14.0));
            assert!(font.metrics.lock().unwrap().indexed.len() <= MAX_GLYPHS);
        }
    }

    #[test]
    fn glyph_cache_distinguishes_fallback_faces_with_the_same_glyph_index() {
        let mut cache = GlyphRasters::default();
        for (face, value) in [
            (GlyphFace::Text, 31),
            (GlyphFace::Emoji, 73),
            (GlyphFace::Cjk, 97),
        ] {
            let key = (face, 12, 28_f32.to_bits());
            let (_, bitmap) =
                cache.get_or_rasterize(key, || (GlyphMetrics::default(), vec![value]));
            assert_eq!(&*bitmap, &[value]);
            let (_, again) = cache.get_or_rasterize(key, || panic!("rasterized a cached face"));
            assert!(Arc::ptr_eq(&bitmap, &again));
        }
    }

    #[test]
    fn glyph_cache_bounds_empty_entries_and_retained_coverage() {
        let mut cache = GlyphRasters::default();
        for index in 0..=MAX_GLYPHS {
            cache.get_or_rasterize((GlyphFace::Text, 1, index as u32), || {
                (GlyphMetrics::default(), vec![])
            });
            assert!(cache.entries.len() <= MAX_GLYPHS);
        }
        let key = (GlyphFace::Emoji, 1, 1);
        let (_, held) =
            cache.get_or_rasterize(key, || (GlyphMetrics::default(), vec![42; MAX_GLYPH_BYTES]));
        assert_eq!(cache.bytes, MAX_GLYPH_BYTES);
        cache.get_or_rasterize((GlyphFace::Emoji, 2, 1), || {
            (GlyphMetrics::default(), vec![7])
        });
        assert_eq!(cache.bytes, 1);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(
            held[0], 42,
            "eviction cannot invalidate the glyph being painted"
        );
        let (_, oversized) = cache.get_or_rasterize((GlyphFace::Emoji, 3, 1), || {
            (GlyphMetrics::default(), vec![3; MAX_GLYPH_BYTES + 1])
        });
        assert_eq!(oversized.len(), MAX_GLYPH_BYTES + 1);
        assert_eq!(
            cache.bytes, 1,
            "oversized glyphs must not evict reusable coverage"
        );
        assert_eq!(cache.entries.len(), 1);
    }
}
