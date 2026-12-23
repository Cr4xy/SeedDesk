//! Colour-independent coverage, prepared once and reused by the GPU atlas.
use super::{gpu_scene::Image, Emphasis, Font, GlyphFace, BOLD_SMEAR, ITALIC_SLANT};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub(super) struct Glyph {
    pub left: i32,
    pub top: i32,
    #[cfg(test)]
    pub advance: f32,
    pub image: Option<Arc<Image>>,
    /// The image is a colour glyph's own picture rather than white coverage
    /// for the text's colour to tint.
    pub colored: bool,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: BTreeMap<(GlyphFace, u16, u32, bool, bool), Glyph>,
    bytes: usize,
}

impl Font {
    #[cfg(test)]
    pub(super) fn gpu_glyph(&self, character: char, size: f32, emphasis: Emphasis) -> Glyph {
        let line = self.layout_line(&character.to_string(), size);
        let Some(glyph) = line.glyphs.first() else {
            return Glyph {
                left: 0,
                top: 0,
                #[cfg(test)]
                advance: 0.0,
                image: None,
                colored: false,
            };
        };
        self.gpu_indexed_glyph(glyph.face, glyph.glyph, size, emphasis)
    }

    pub(super) fn gpu_indexed_glyph(
        &self,
        face: seeddesk_ui::text_layout::FaceId,
        glyph: u16,
        size: f32,
        emphasis: Emphasis,
    ) -> Glyph {
        let cache_face = if self.resolve_bundled_face(face).is_some() {
            GlyphFace::Bundled(face.0)
        } else {
            GlyphFace::BuiltIn(face.0)
        };
        let key = (
            cache_face,
            glyph,
            size.to_bits(),
            emphasis.bold,
            emphasis.italic,
        );
        let mut cache = self
            .gpu_glyphs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(glyph) = cache.entries.get(&key) {
            return glyph.clone();
        }
        let (metrics, bitmap, colored) = self.rasterize_indexed_colored(face, glyph, size);
        let mut glyph = Glyph {
            left: metrics.xmin,
            top: -(metrics.height as i32) - metrics.ymin,
            #[cfg(test)]
            advance: metrics.advance_width,
            image: None,
            colored: colored.is_some(),
        };
        if let Some(premultiplied) = colored.filter(|_| metrics.width > 0 && metrics.height > 0) {
            // GPU atlas expects straight alpha; color glyphs ignore bold/italic.
            let rgba = premultiplied
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| {
                    let transparent = super::Color(0, 0, 0); // theme-ratchet: content
                    let color = super::unpremultiplied(pixel).unwrap_or(transparent);
                    [color.0, color.1, color.2, pixel[3]]
                })
                .collect();
            glyph.image = Some(Arc::new(Image {
                width: metrics.width as u32,
                height: metrics.height as u32,
                rgba,
            }));
        } else if metrics.width > 0 && metrics.height > 0 {
            let smear = if emphasis.bold {
                (size * BOLD_SMEAR).ceil().max(1.0) as usize
            } else {
                0
            };
            let lean = |row: usize| {
                if emphasis.italic {
                    ITALIC_SLANT * (metrics.height as i32 + metrics.ymin - row as i32) as f32
                } else {
                    0.0
                }
            };
            let behind = lean(0).min(lean(metrics.height - 1)).floor() as i32;
            let ahead = lean(0).max(lean(metrics.height - 1)).floor() as i32;
            let width = metrics.width + smear + (ahead - behind) as usize + 1;
            let mut rgba = vec![0; width * metrics.height * 4];
            for row in 0..metrics.height {
                let shift = lean(row).floor();
                let weight = ((1.0 - (lean(row) - shift)) * 256.0).round() as u32;
                let mut previous = 0;
                for column in 0..metrics.width + smear + usize::from(weight < 256) {
                    let coverage = (0..=smear)
                        .filter_map(|back| {
                            column
                                .checked_sub(back)
                                .filter(|x| *x < metrics.width)
                                .map(|x| u32::from(bitmap[row * metrics.width + x]))
                        })
                        .max()
                        .unwrap_or(0);
                    let alpha = ((coverage * weight + previous * (256 - weight) + 128) / 256) as u8;
                    previous = coverage;
                    let x = column + (shift as i32 - behind) as usize;
                    let offset = (row * width + x) * 4;
                    rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, alpha]);
                }
            }
            glyph.left += behind;
            glyph.image = Some(Arc::new(Image {
                width: width as u32,
                height: metrics.height as u32,
                rgba: rgba.into(),
            }));
        }
        let bytes = glyph.image.as_ref().map_or(0, |image| image.rgba.len());
        const MAX_BYTES: usize = 16 * 1024 * 1024;
        if bytes <= MAX_BYTES {
            if cache.entries.len() >= 4096 || cache.bytes + bytes > MAX_BYTES {
                cache.entries.clear();
                cache.bytes = 0;
            }
            cache.bytes += bytes;
            cache.entries.insert(key, glyph.clone());
        }
        glyph
    }
}
