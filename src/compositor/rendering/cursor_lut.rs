//! Hardware cursor CPU color-LUT transform cache (`docs/agents/reference/RENDER_ENGINE.md` §3.1).
//!
//! Hardware cursor planes bypass main GPU composition so pointer motion costs
//! an atomic KMS plane position update rather than a full-frame repaint. When
//! per-output SDR color management (3x3 primaries/tint matrix, 1D UNORM16
//! transfer LUTs, or 1D UNORM16 calibration LUTs) is active, transforming the
//! small 64–256 px cursor bitmap once on CPU whenever either the cursor pixels
//! or the output color transform changes keeps pointer motion at zero CPU/GPU
//! composition cost while matching the output's exact SDR color pipeline.

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::color::{
    linear_to_srgb, srgb_to_linear, AlphaMode, TransferCurve, IDENTITY_MATRIX,
};
use sha2::{Digest, Sha256};

use crate::desktop_protocol::OutputColorDeclaration;

/// Maximum hardware cursor width or height (in device pixels) accepted by
/// [`CursorLutCache`]. Larger cursors must fall back to composited drawing.
pub(in crate::compositor) const MAX_CURSOR_DIMENSION: u32 = 256;

pub(in crate::compositor) const IDENTITY_MATRIX_3X3_F32: [[f32; 3]; 3] =
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

const MAX_MATRIX_COEFFICIENT: f32 = 16.0;

/// Content-addressed fingerprint of an output's active cursor color transform
/// (active flag, alpha mode, 3x3 matrix, decode/encode transfer LUTs, and
/// calibration LUTs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::compositor) struct OutputColorKey {
    pub(in crate::compositor) active: bool,
    pub(in crate::compositor) digest: [u8; 32],
}

/// Output SDR color pipeline for CPU cursor bitmaps, matching `crates/seeddesk-core/src/color.rs`
/// and `crates/seeddesk-render/src/color.rs`:
/// `RGBA8 -> (unpremultiply) -> sRGB EOTF or decode LUT -> 3x3 linear matrix -> clamp/encode LUT or
/// sRGB OETF -> (calibration LUT) -> (repremultiply) -> RGBA8`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct OutputCursorColor {
    /// Whether output color management is active on this output. When `false`,
    /// the cache takes the 0-LSB untouched identity fast path.
    pub(in crate::compositor) active: bool,
    /// Row-major 3x3 linear RGB primaries/chromatic-adaptation matrix.
    pub(in crate::compositor) matrix_3x3: [[f32; 3]; 3],
    /// Optional per-channel 1D UNORM16 decode LUTs (encoded -> linear).
    /// When `None`, exact analytic IEC 61966-2-1 `srgb_to_linear` is used.
    pub(in crate::compositor) decode_luts: Option<[TransferCurve; 3]>,
    /// Optional per-channel 1D UNORM16 output transfer LUTs (linear -> encoded).
    /// When `None`, exact analytic IEC 61966-2-1 `linear_to_srgb` is used.
    pub(in crate::compositor) encode_luts: Option<[TransferCurve; 3]>,
    /// Optional per-channel 1D UNORM16 display calibration LUTs applied after
    /// transfer encoding.
    pub(in crate::compositor) calibration_luts: Option<[TransferCurve; 3]>,
    /// Whether input/output cursor RGBA8 pixels carry straight or premultiplied
    /// alpha.
    pub(in crate::compositor) alpha_mode: AlphaMode,
}

impl Default for OutputCursorColor {
    fn default() -> Self {
        Self::identity()
    }
}

impl OutputCursorColor {
    #[must_use]
    pub(in crate::compositor) fn identity() -> Self {
        Self {
            active: false,
            matrix_3x3: IDENTITY_MATRIX_3X3_F32,
            decode_luts: None,
            encode_luts: None,
            calibration_luts: None,
            alpha_mode: AlphaMode::Straight,
        }
    }

    pub(in crate::compositor) fn from_output_color_declaration(
        declaration: &OutputColorDeclaration,
        alpha_mode: AlphaMode,
    ) -> Result<Self> {
        if declaration.is_identity() {
            return Ok(Self {
                alpha_mode,
                ..Self::identity()
            });
        }
        let legacy = declaration
            .legacy_transform()
            .context("compile legacy SDR color transform for hardware cursor")?;
        let transform = Self {
            active: true,
            matrix_3x3: legacy.shader_matrix(),
            decode_luts: Some(legacy.decode_luts().clone()),
            encode_luts: Some(legacy.encode_luts().clone()),
            calibration_luts: declaration.calibration.clone(),
            alpha_mode,
        };
        transform.validate()?;
        Ok(transform)
    }

    pub(in crate::compositor) fn validate(&self) -> Result<()> {
        for row in &self.matrix_3x3 {
            for &coeff in row {
                ensure!(
                    coeff.is_finite() && coeff.abs() <= MAX_MATRIX_COEFFICIENT,
                    "cursor color matrix coefficient {coeff} is outside finite range [-{MAX_MATRIX_COEFFICIENT}, {MAX_MATRIX_COEFFICIENT}]"
                );
            }
        }
        if let Some(curves) = &self.decode_luts {
            for curve in curves {
                curve
                    .validate()
                    .context("invalid cursor decode transfer LUT")?;
            }
        }
        if let Some(curves) = &self.encode_luts {
            for curve in curves {
                curve
                    .validate()
                    .context("invalid cursor encode transfer LUT")?;
            }
        }
        if let Some(curves) = &self.calibration_luts {
            for curve in curves {
                curve.validate().context("invalid cursor calibration LUT")?;
            }
        }
        Ok(())
    }

    #[must_use]
    pub(in crate::compositor) fn is_identity(&self) -> bool {
        if !self.active {
            return true;
        }
        let matrix_is_identity = matrix_is_exact_identity(&self.matrix_3x3);
        if !matrix_is_identity {
            return false;
        }
        let calibration_is_identity = self
            .calibration_luts
            .as_ref()
            .is_none_or(|luts| luts.iter().all(TransferCurve::is_identity));
        if !calibration_is_identity {
            return false;
        }
        match (&self.decode_luts, &self.encode_luts) {
            // Exact analytic sRGB EOTF followed by exact analytic sRGB OETF with
            // identity matrix and no calibration is algebraically exact identity.
            (None, None) => true,
            (Some(dec), Some(enc)) => {
                dec.iter().all(TransferCurve::is_identity)
                    && enc.iter().all(TransferCurve::is_identity)
            }
            _ => false,
        }
    }

    #[must_use]
    pub(in crate::compositor) fn key(&self) -> OutputColorKey {
        if self.is_identity() {
            return OutputColorKey {
                active: false,
                digest: [0u8; 32],
            };
        }
        let mut hasher = Sha256::new();
        hasher.update(b"seeddesk-cursor-lut-color-v1\0");
        hasher.update([u8::from(self.active)]);
        hasher.update([match self.alpha_mode {
            AlphaMode::Straight => 0u8,
            AlphaMode::Premultiplied => 1u8,
        }]);
        for row in &self.matrix_3x3 {
            for &coeff in row {
                let normalized = if coeff == 0.0 { 0.0f32 } else { coeff };
                hasher.update(normalized.to_le_bytes());
            }
        }
        hash_optional_curves(&mut hasher, self.decode_luts.as_ref());
        hash_optional_curves(&mut hasher, self.encode_luts.as_ref());
        hash_optional_curves(&mut hasher, self.calibration_luts.as_ref());
        OutputColorKey {
            active: true,
            digest: hasher.finalize().into(),
        }
    }

    #[must_use]
    pub(in crate::compositor) fn apply_pixel(&self, pixel: [u8; 4]) -> [u8; 4] {
        if self.is_identity() {
            return pixel;
        }
        let alpha_u8 = pixel[3];
        if alpha_u8 == 0 {
            return [0u8; 4];
        }
        let alpha = f64::from(alpha_u8) / 255.0;
        let straight = match self.alpha_mode {
            AlphaMode::Straight => [
                f64::from(pixel[0]) / 255.0,
                f64::from(pixel[1]) / 255.0,
                f64::from(pixel[2]) / 255.0,
            ],
            AlphaMode::Premultiplied => [
                (f64::from(pixel[0]) / 255.0 / alpha).clamp(0.0, 1.0),
                (f64::from(pixel[1]) / 255.0 / alpha).clamp(0.0, 1.0),
                (f64::from(pixel[2]) / 255.0 / alpha).clamp(0.0, 1.0),
            ],
        };

        let linear = match &self.decode_luts {
            Some(luts) => [
                sample_curve(&luts[0], straight[0]),
                sample_curve(&luts[1], straight[1]),
                sample_curve(&luts[2], straight[2]),
            ],
            None => [
                srgb_to_linear(straight[0]).unwrap_or(0.0),
                srgb_to_linear(straight[1]).unwrap_or(0.0),
                srgb_to_linear(straight[2]).unwrap_or(0.0),
            ],
        };

        let m = [
            [
                f64::from(self.matrix_3x3[0][0]),
                f64::from(self.matrix_3x3[0][1]),
                f64::from(self.matrix_3x3[0][2]),
            ],
            [
                f64::from(self.matrix_3x3[1][0]),
                f64::from(self.matrix_3x3[1][1]),
                f64::from(self.matrix_3x3[1][2]),
            ],
            [
                f64::from(self.matrix_3x3[2][0]),
                f64::from(self.matrix_3x3[2][1]),
                f64::from(self.matrix_3x3[2][2]),
            ],
        ];
        let mapped = [
            m[0][0] * linear[0] + m[0][1] * linear[1] + m[0][2] * linear[2],
            m[1][0] * linear[0] + m[1][1] * linear[1] + m[1][2] * linear[2],
            m[2][0] * linear[0] + m[2][1] * linear[1] + m[2][2] * linear[2],
        ];

        let encoded = match &self.encode_luts {
            Some(luts) => [
                sample_curve(&luts[0], mapped[0]),
                sample_curve(&luts[1], mapped[1]),
                sample_curve(&luts[2], mapped[2]),
            ],
            None => [
                linear_to_srgb(mapped[0]).unwrap_or(0.0),
                linear_to_srgb(mapped[1]).unwrap_or(0.0),
                linear_to_srgb(mapped[2]).unwrap_or(0.0),
            ],
        };

        let calibrated = match &self.calibration_luts {
            Some(luts) => [
                sample_curve(&luts[0], encoded[0]),
                sample_curve(&luts[1], encoded[1]),
                sample_curve(&luts[2], encoded[2]),
            ],
            None => encoded,
        };

        let out_rgb = match self.alpha_mode {
            AlphaMode::Straight => calibrated,
            AlphaMode::Premultiplied => [
                calibrated[0] * alpha,
                calibrated[1] * alpha,
                calibrated[2] * alpha,
            ],
        };

        [
            quantize_u8(out_rgb[0]),
            quantize_u8(out_rgb[1]),
            quantize_u8(out_rgb[2]),
            alpha_u8,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct CursorTransformResult<'a> {
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
    pub(in crate::compositor) pixels: &'a [u8],
    pub(in crate::compositor) cache_hit: bool,
    pub(in crate::compositor) identity_bypass: bool,
    /// `true` when the hardware cursor plane buffer must be re-uploaded; `false` on cache hit
    /// (pointer motion updates only the KMS cursor plane `(x, y)` coordinates).
    pub(in crate::compositor) cursor_plane_dirty: bool,
}

/// Per-output / per-device CPU color-LUT transform cache for small hardware
/// cursor bitmaps (`width <= 256`, `height <= 256`).
#[derive(Clone, Debug, Default)]
pub(in crate::compositor) struct CursorLutCache {
    last_cursor_hash: Option<[u8; 32]>,
    last_dimensions: Option<(u32, u32)>,
    last_color_key: Option<OutputColorKey>,
    cached_pixels: Vec<u8>,
    cache_hits: u64,
    cache_misses: u64,
    identity_bypasses: u64,
}

impl CursorLutCache {
    #[must_use]
    pub(in crate::compositor) fn new() -> Self {
        Self::default()
    }

    /// Transforms or returns the cached RGBA8 cursor bitmap for `color`; rejects zero dimensions,
    /// sizes over `256x256`, mismatched length, or invalid matrices/LUTs without corrupting cache.
    pub(in crate::compositor) fn transform_cursor(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
        color: &OutputCursorColor,
    ) -> Result<CursorTransformResult<'_>> {
        ensure!(
            width > 0 && height > 0,
            "hardware cursor dimensions must be positive, got {width}x{height}"
        );
        if width > MAX_CURSOR_DIMENSION || height > MAX_CURSOR_DIMENSION {
            bail!(
                "hardware cursor dimensions {width}x{height} exceed maximum {MAX_CURSOR_DIMENSION}x{MAX_CURSOR_DIMENSION}"
            );
        }
        let expected_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .context("hardware cursor byte size overflow")?;
        ensure!(
            rgba8.len() == expected_bytes,
            "hardware cursor RGBA8 slice length {} does not match {width}x{height}x4 ({expected_bytes})",
            rgba8.len()
        );
        color.validate()?;

        let cursor_hash = hash_cursor_bitmap(width, height, rgba8);
        let color_key = color.key();
        let identity_bypass = color.is_identity();

        if self.last_cursor_hash == Some(cursor_hash)
            && self.last_dimensions == Some((width, height))
            && self.last_color_key == Some(color_key)
        {
            self.cache_hits = self.cache_hits.saturating_add(1);
            return Ok(CursorTransformResult {
                width,
                height,
                pixels: &self.cached_pixels,
                cache_hit: true,
                identity_bypass,
                cursor_plane_dirty: false,
            });
        }

        self.cache_misses = self.cache_misses.saturating_add(1);
        self.cached_pixels.clear();
        self.cached_pixels.reserve(expected_bytes);

        if identity_bypass {
            self.identity_bypasses = self.identity_bypasses.saturating_add(1);
            self.cached_pixels.extend_from_slice(rgba8);
        } else {
            let (pixels, remainder) = rgba8.as_chunks::<4>();
            debug_assert!(remainder.is_empty());
            for &pixel in pixels {
                let transformed = color.apply_pixel(pixel);
                self.cached_pixels.extend_from_slice(&transformed);
            }
        }

        self.last_cursor_hash = Some(cursor_hash);
        self.last_dimensions = Some((width, height));
        self.last_color_key = Some(color_key);

        Ok(CursorTransformResult {
            width,
            height,
            pixels: &self.cached_pixels,
            cache_hit: false,
            identity_bypass,
            cursor_plane_dirty: true,
        })
    }

    /// Resolves the hardware cursor bitmap on pointer motion at `(_pointer_x, _pointer_y)`.
    /// Pointer coordinates are intentionally excluded from the cache key so motion hits the cache
    /// with zero pixel work and never triggers a full-frame repaint.
    pub(in crate::compositor) fn transform_cursor_at_pointer(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
        color: &OutputCursorColor,
        _pointer_x: i32,
        _pointer_y: i32,
    ) -> Result<CursorTransformResult<'_>> {
        self.transform_cursor(width, height, rgba8, color)
    }

    pub(in crate::compositor) fn invalidate(&mut self) {
        self.last_cursor_hash = None;
        self.last_dimensions = None;
        self.last_color_key = None;
        self.cached_pixels.clear();
    }

    #[must_use]
    pub(in crate::compositor) fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    #[must_use]
    pub(in crate::compositor) fn cache_misses(&self) -> u64 {
        self.cache_misses
    }

    #[must_use]
    pub(in crate::compositor) fn identity_bypasses(&self) -> u64 {
        self.identity_bypasses
    }

    #[must_use]
    pub(in crate::compositor) fn cached_color_key(&self) -> Option<OutputColorKey> {
        self.last_color_key
    }
}

fn matrix_is_exact_identity(m: &[[f32; 3]; 3]) -> bool {
    for r in 0..3 {
        for c in 0..3 {
            let expected = IDENTITY_MATRIX[r][c] as f32;
            if m[r][c] != expected {
                return false;
            }
        }
    }
    true
}

fn hash_optional_curves(hasher: &mut Sha256, curves: Option<&[TransferCurve; 3]>) {
    match curves {
        None => hasher.update([0u8]),
        Some(channels) => {
            hasher.update([1u8]);
            for curve in channels {
                let samples = curve.samples();
                hasher.update((samples.len() as u32).to_le_bytes());
                for &sample in samples {
                    hasher.update(sample.to_le_bytes());
                }
            }
        }
    }
}

fn hash_cursor_bitmap(width: u32, height: u32, rgba8: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"seeddesk-cursor-bitmap-v1\0");
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    hasher.update(rgba8);
    hasher.finalize().into()
}

#[inline]
fn sample_curve(curve: &TransferCurve, x: f64) -> f64 {
    curve.sample(x.clamp(0.0, 1.0)).unwrap_or(0.0)
}

#[inline]
fn quantize_u8(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::PhysicalOutputTarget;
    use seeddesk_core::color::{
        ColorMatrix, SdrColorTransform, SdrImageDescription, SdrPrimaries, SdrTransfer,
        MATRIX_SCALE,
    };

    fn make_pattern_cursor(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                let r = ((x * 7 + y * 3) % 256) as u8;
                let g = ((x * 5 + y * 11) % 256) as u8;
                let b = ((x * 13 + y * 2) % 256) as u8;
                let a = if (x + y) % 5 == 0 {
                    0
                } else if (x + y) % 3 == 0 {
                    128
                } else {
                    255
                };
                pixels.extend_from_slice(&[r, g, b, a]);
            }
        }
        pixels
    }

    #[test]
    fn identity_and_inactive_fast_path_preserves_every_rgba8_byte_bit_for_bit() {
        let mut cache = CursorLutCache::new();
        let src = make_pattern_cursor(64, 64);

        // Inactive color management must return exact 0-LSB untouched source bytes.
        let inactive = OutputCursorColor {
            active: false,
            matrix_3x3: [[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]],
            ..OutputCursorColor::identity()
        };
        assert!(inactive.is_identity());
        let first = cache.transform_cursor(64, 64, &src, &inactive).unwrap();
        assert_eq!(first.pixels, src.as_slice());
        assert!(first.identity_bypass);
        assert!(!first.cache_hit);
        assert!(first.cursor_plane_dirty);

        // Active color management with exact identity matrix and analytic sRGB curves
        // also takes the 0-LSB exact passthrough and hits the same identity key.
        let active_identity = OutputCursorColor {
            active: true,
            matrix_3x3: IDENTITY_MATRIX_3X3_F32,
            decode_luts: None,
            encode_luts: None,
            calibration_luts: Some([
                TransferCurve::identity(),
                TransferCurve::identity(),
                TransferCurve::identity(),
            ]),
            alpha_mode: AlphaMode::Straight,
        };
        assert!(active_identity.is_identity());
        let second = cache
            .transform_cursor(64, 64, &src, &active_identity)
            .unwrap();
        assert_eq!(second.pixels, src.as_slice());
        assert!(second.identity_bypass);
        assert!(second.cache_hit);
        assert!(!second.cursor_plane_dirty);
        assert_eq!(cache.identity_bypasses(), 1);
    }

    #[test]
    fn matrix_transfer_and_calibration_luts_match_reference_color_math() {
        let mut cache = CursorLutCache::new();

        let matrix = [
            [0.90f32, 0.08, 0.02],
            [0.04, 0.86, 0.05],
            [0.01, 0.03, 0.72],
        ];
        let gamma22_encode = TransferCurve::new(
            (0..=255)
                .map(|i| {
                    let x = f64::from(i) / 255.0;
                    (x.powf(1.0 / 2.2) * f64::from(u16::MAX)).round() as u16
                })
                .collect(),
        )
        .unwrap();
        let raised_black_cal = TransferCurve::new(vec![3277, 36044, 65535]).unwrap();

        let color = OutputCursorColor {
            active: true,
            matrix_3x3: matrix,
            decode_luts: None,
            encode_luts: Some([
                gamma22_encode.clone(),
                gamma22_encode.clone(),
                gamma22_encode.clone(),
            ]),
            calibration_luts: Some([
                raised_black_cal.clone(),
                raised_black_cal.clone(),
                raised_black_cal.clone(),
            ]),
            alpha_mode: AlphaMode::Straight,
        };

        let samples: [[u8; 4]; 6] = [
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [220, 40, 20, 255],
            [30, 180, 240, 200],
            [128, 128, 128, 128],
            [200, 100, 50, 0], // fully transparent -> [0, 0, 0, 0]
        ];
        let mut src = Vec::with_capacity(samples.len() * 4);
        for px in samples {
            src.extend_from_slice(&px);
        }

        let res = cache.transform_cursor(3, 2, &src, &color).unwrap();
        assert!(!res.identity_bypass);
        assert!(!res.cache_hit);

        let srgb_dec = TransferCurve::srgb_decode();
        let ref_transform = SdrColorTransform::new(
            [srgb_dec.clone(), srgb_dec.clone(), srgb_dec],
            matrix.map(|row| row.map(|v| (f64::from(v) * f64::from(MATRIX_SCALE)).round() as i32)),
            [
                gamma22_encode.clone(),
                gamma22_encode.clone(),
                gamma22_encode,
            ],
        )
        .unwrap();

        for (idx, px) in samples.iter().enumerate() {
            let actual = [
                res.pixels[idx * 4],
                res.pixels[idx * 4 + 1],
                res.pixels[idx * 4 + 2],
                res.pixels[idx * 4 + 3],
            ];
            if px[3] == 0 {
                assert_eq!(actual, [0, 0, 0, 0]);
                continue;
            }
            let ref_rgba = ref_transform
                .apply_rgba(
                    [
                        f32::from(px[0]) / 255.0,
                        f32::from(px[1]) / 255.0,
                        f32::from(px[2]) / 255.0,
                        f32::from(px[3]) / 255.0,
                    ],
                    AlphaMode::Straight,
                )
                .unwrap();
            let expected = [
                (raised_black_cal.sample(f64::from(ref_rgba[0])).unwrap() * 255.0).round() as u8,
                (raised_black_cal.sample(f64::from(ref_rgba[1])).unwrap() * 255.0).round() as u8,
                (raised_black_cal.sample(f64::from(ref_rgba[2])).unwrap() * 255.0).round() as u8,
                px[3],
            ];
            for ch in 0..3 {
                assert!(
                    actual[ch].abs_diff(expected[ch]) <= 1,
                    "pixel {idx} channel {ch}: actual={} expected={}",
                    actual[ch],
                    expected[ch]
                );
            }
            assert_eq!(actual[3], expected[3]);
        }

        let premul_decl = OutputColorDeclaration {
            target: PhysicalOutputTarget {
                name: "DP-1".into(),
                incarnation: 1,
                capability_revision: 1,
                monitor_fingerprint: None,
            },
            encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
            linear_adjustment: ColorMatrix::new([
                [MATRIX_SCALE / 2, 0, 0],
                [0, MATRIX_SCALE, 0],
                [0, 0, MATRIX_SCALE],
            ])
            .unwrap(),
            calibration: None,
            profile: None,
        };
        let premul_color = OutputCursorColor::from_output_color_declaration(
            &premul_decl,
            AlphaMode::Premultiplied,
        )
        .unwrap();
        // Premultiplied 50%-alpha pure white: straight [1, 1, 1], a=128 -> premul [128, 128, 128, 128].
        // After 0.5 linear gain on R: linear R = 0.5 -> sRGB ~0.7353 -> premul * (128/255) ~94.
        let premul_res = cache
            .transform_cursor(1, 1, &[128, 128, 128, 128], &premul_color)
            .unwrap();
        assert!(
            (92..=96).contains(&premul_res.pixels[0]),
            "expected premultiplied attenuated red ~94, got {:?}",
            premul_res.pixels
        );
        assert_eq!(premul_res.pixels[1], 128);
        assert_eq!(premul_res.pixels[2], 128);
        assert_eq!(premul_res.pixels[3], 128);
    }

    #[test]
    fn pointer_motion_hits_cache_with_zero_recomputation_and_changes_invalidate() {
        let mut cache = CursorLutCache::new();
        let cursor_a = make_pattern_cursor(64, 64);
        let mut cursor_b = cursor_a.clone();
        cursor_b[0] = cursor_b[0].wrapping_add(17);

        let swap_rb = OutputCursorColor {
            active: true,
            matrix_3x3: [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
            ..OutputCursorColor::identity()
        };
        let warm_tint = OutputCursorColor {
            active: true,
            matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 0.9, 0.0], [0.0, 0.0, 0.8]],
            ..OutputCursorColor::identity()
        };

        let initial = cache
            .transform_cursor_at_pointer(64, 64, &cursor_a, &swap_rb, 100, 100)
            .unwrap();
        assert!(!initial.cache_hit);
        assert!(initial.cursor_plane_dirty);
        let transformed_a = initial.pixels.to_vec();

        for step in 0..1000 {
            let moved = cache
                .transform_cursor_at_pointer(
                    64,
                    64,
                    &cursor_a,
                    &swap_rb,
                    100 + step,
                    100 + step * 2,
                )
                .unwrap();
            assert!(moved.cache_hit);
            assert!(!moved.cursor_plane_dirty);
            assert_eq!(moved.pixels, transformed_a.as_slice());
        }
        assert_eq!(cache.cache_misses(), 1);
        assert_eq!(cache.cache_hits(), 1000);

        let new_cursor = cache
            .transform_cursor_at_pointer(64, 64, &cursor_b, &swap_rb, 500, 500)
            .unwrap();
        assert!(!new_cursor.cache_hit);
        assert!(new_cursor.cursor_plane_dirty);
        assert_eq!(cache.cache_misses(), 2);

        let new_color = cache
            .transform_cursor_at_pointer(64, 64, &cursor_b, &warm_tint, 500, 500)
            .unwrap();
        assert!(!new_color.cache_hit);
        assert!(new_color.cursor_plane_dirty);
        assert_eq!(cache.cache_misses(), 3);
        assert_eq!(cache.cached_color_key(), Some(warm_tint.key()));
    }

    #[test]
    fn rejects_oversized_zero_dimension_truncated_and_non_finite_inputs() {
        let mut cache = CursorLutCache::new();
        let identity = OutputCursorColor::identity();

        let oversized_w = vec![0u8; 257 * 64 * 4];
        assert!(cache
            .transform_cursor(257, 64, &oversized_w, &identity)
            .is_err());
        let oversized_h = vec![0u8; 64 * 257 * 4];
        assert!(cache
            .transform_cursor(64, 257, &oversized_h, &identity)
            .is_err());

        let max_cursor = vec![0xffu8; 256 * 256 * 4];
        let ok = cache
            .transform_cursor(256, 256, &max_cursor, &identity)
            .unwrap();
        assert_eq!(ok.pixels.len(), 256 * 256 * 4);

        assert!(cache.transform_cursor(0, 64, &[], &identity).is_err());
        assert!(cache.transform_cursor(64, 0, &[], &identity).is_err());
        assert!(cache
            .transform_cursor(16, 16, &[0u8; 16 * 16 * 4 - 4], &identity)
            .is_err());

        let nan_color = OutputCursorColor {
            active: true,
            matrix_3x3: [[f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            ..OutputCursorColor::identity()
        };
        assert!(cache
            .transform_cursor(1, 1, &[255, 255, 255, 255], &nan_color)
            .is_err());
        let huge_color = OutputCursorColor {
            active: true,
            matrix_3x3: [[32.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            ..OutputCursorColor::identity()
        };
        assert!(cache
            .transform_cursor(1, 1, &[255, 255, 255, 255], &huge_color)
            .is_err());
    }
}
