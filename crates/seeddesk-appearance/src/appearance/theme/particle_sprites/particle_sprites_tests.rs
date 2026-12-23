use super::test_fixtures::{faceted_leaded_diamond, slotted_medallion, svg_chevron_emblem};
use super::*;

#[test]
fn faceted_diamond_medallion_and_svg_sprites_validate_and_rasterize_deterministically() {
    for (name, sprite) in [
        ("diamond", faceted_leaded_diamond()),
        ("medallion", slotted_medallion()),
        ("chevron", svg_chevron_emblem()),
    ] {
        sprite
            .validate()
            .unwrap_or_else(|e| panic!("{name} failed: {e}"));
        let first = sprite.rasterize().unwrap();
        let second = sprite.rasterize().unwrap();
        assert_eq!(first, second, "{name} rasterization must be deterministic");
        assert_eq!(first.width, CUSTOM_SPRITE_RASTER_SIZE);
        assert_eq!(first.height, CUSTOM_SPRITE_RASTER_SIZE);
        assert_eq!(
            first.rgba.len(),
            (CUSTOM_SPRITE_RASTER_SIZE * CUSTOM_SPRITE_RASTER_SIZE * 4) as usize
        );
        assert_ne!(first.id, 0);

        // Premultiplied invariant and guaranteed 1-texel transparent outer border.
        let size = CUSTOM_SPRITE_RASTER_SIZE as usize;
        for py in 0..size {
            for px in 0..size {
                let idx = (py * size + px) * 4;
                let [r, g, b, a] = [
                    first.rgba[idx],
                    first.rgba[idx + 1],
                    first.rgba[idx + 2],
                    first.rgba[idx + 3],
                ];
                assert!(
                    r <= a && g <= a && b <= a,
                    "{name} violated premultiplied invariant at ({px},{py}): [{r},{g},{b},{a}]"
                );
                if px == 0 || py == 0 || px == size - 1 || py == size - 1 {
                    assert_eq!(
                        [r, g, b, a],
                        [0, 0, 0, 0],
                        "{name} border must be transparent at ({px},{py})"
                    );
                }
            }
        }
    }

    // Faceted diamond has lit upper-left, shaded lower-right, dark rim edge, and tumble shading.
    let diamond = faceted_leaded_diamond().rasterize().unwrap();
    assert!(diamond.tumble_shade);
    let px = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 64 + x) * 4;
        [
            diamond.rgba[i],
            diamond.rgba[i + 1],
            diamond.rgba[i + 2],
            diamond.rgba[i + 3],
        ]
    };
    let lit = px(26, 24); // upper-left facet + glint
    let shaded = px(38, 38); // lower-right shaded facet
    let rim = px(32, 3); // top diamond rim stroke
    assert!(
        lit[1] > shaded[1],
        "lit facet has stronger highlight: {lit:?} vs {shaded:?}"
    );
    assert!(
        shaded[0] < 200 && shaded[3] == 255,
        "shaded facet darkens tint: {shaded:?}"
    );
    assert!(
        rim[2] > 100 && rim[3] > 100,
        "rim stroke encodes dark leading tone: {rim:?}"
    );

    // Medallion center cutout removes alpha at the exact center while keeping outer ring opaque.
    let medallion = slotted_medallion().rasterize().unwrap();
    let center = &medallion.rgba[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
    let outer = &medallion.rgba[(32 * 64 + 50) * 4..(32 * 64 + 50) * 4 + 4];
    assert_eq!(center, &[0, 0, 0, 0], "cutout clears center");
    assert_eq!(outer[3], 255, "outer medallion ring stays opaque");
}

#[test]
fn tone_outline_alias_deserializes_as_rim() {
    let sprite: CustomSprite = serde_json::from_value(serde_json::json!({
        "shapes": [
            { "kind": "circle", "center": [0.0, 0.0], "radius": 0.6, "tone": "outline" }
        ]
    }))
    .unwrap();
    let SpriteShape::Circle { tone, .. } = &sprite.shapes[0] else {
        panic!("expected circle");
    };
    assert_eq!(*tone, SpriteTone::Rim);
    sprite.validate().unwrap();
}

#[test]
fn sprite_keys_validate_strict_ascii_slugs() {
    assert!(is_valid_sprite_key("diamond"));
    assert!(is_valid_sprite_key("shard-01_a"));
    assert!(is_valid_sprite_key("a"));
    assert!(is_valid_sprite_key(
        &"a".repeat(MAX_CUSTOM_SPRITE_KEY_BYTES)
    ));

    for bad in [
        "",
        "-leading-dash",
        "_leading_underscore",
        "UpperCase",
        "has space",
        "path/traversal",
        "dot.name",
        "non_ascii_é",
        &"a".repeat(MAX_CUSTOM_SPRITE_KEY_BYTES + 1),
    ] {
        assert!(!is_valid_sprite_key(bad), "expected key {bad:?} to fail");
    }
}

#[test]
fn invalid_bounds_dos_caps_and_degenerate_sprites_are_refused() {
    // Empty shapes
    assert!(CustomSprite {
        shapes: Vec::new(),
        tumble_shade: false,
    }
    .validate()
    .is_err());

    // Too many shapes (> 16)
    assert!(CustomSprite {
        shapes: vec![
            SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.2,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            };
            MAX_CUSTOM_SPRITE_SHAPES + 1
        ],
        tumble_shade: false,
    }
    .validate()
    .is_err());

    // Too many vertices (> 64)
    let many_pts: Vec<[f32; 2]> = (0..=MAX_CUSTOM_SPRITE_VERTICES)
        .map(|i| {
            let a = i as f32 * std::f32::consts::TAU / (MAX_CUSTOM_SPRITE_VERTICES + 1) as f32;
            [a.cos() * 0.5, a.sin() * 0.5]
        })
        .collect();
    assert!(CustomSprite {
        shapes: vec![SpriteShape::Polygon {
            points: many_pts,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        }],
        tumble_shade: false,
    }
    .validate()
    .is_err());

    // Coordinates outside [-1.0, 1.0] or non-finite
    for bad_coord in [1.01, -1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(CustomSprite {
            shapes: vec![SpriteShape::Circle {
                center: [bad_coord, 0.0],
                radius: 0.3,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            }],
            tumble_shade: false,
        }
        .validate()
        .is_err());
    }

    // Invalid radius / stroke width / opacity
    for bad in [
        SpriteShape::Circle {
            center: [0.0, 0.0],
            radius: 0.001,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        },
        SpriteShape::Circle {
            center: [0.0, 0.0],
            radius: 1.5,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        },
        SpriteShape::Ring {
            center: [0.0, 0.0],
            radius: 0.5,
            width: 0.001,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        },
        SpriteShape::Stroke {
            points: vec![[-0.5, 0.0], [0.5, 0.0]],
            width: 1.5,
            closed: false,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        },
        SpriteShape::Circle {
            center: [0.0, 0.0],
            radius: 0.5,
            tone: SpriteTone::Own,
            opacity: 1.2,
            cut: false,
        },
        SpriteShape::Circle {
            center: [0.0, 0.0],
            radius: 0.5,
            tone: SpriteTone::Own,
            opacity: -0.1,
            cut: false,
        },
        // Degenerate zero-area collinear polygon
        SpriteShape::Polygon {
            points: vec![[-0.5, 0.0], [0.0, 0.0], [0.5, 0.0]],
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        },
    ] {
        assert!(CustomSprite {
            shapes: vec![bad],
            tumble_shade: false,
        }
        .validate()
        .is_err());
    }

    // Completely cut away sprite fails positive visible coverage check
    assert!(CustomSprite {
        shapes: vec![
            SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.5,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.8,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: true,
            },
        ],
        tumble_shade: false,
    }
    .validate()
    .is_err());

    // Zero-opacity-only sprite fails visibility check
    assert!(CustomSprite {
        shapes: vec![SpriteShape::Circle {
            center: [0.0, 0.0],
            radius: 0.8,
            tone: SpriteTone::Own,
            opacity: 0.0,
            cut: false,
        }],
        tumble_shade: false,
    }
    .validate()
    .is_err());
}

#[test]
fn svg_path_parser_rejects_oversized_unsupported_and_malformed_paths() {
    let oversized = format!("M 0 0 {}", "L 0.1 0.1 ".repeat(300));
    assert!(oversized.len() > MAX_CUSTOM_SPRITE_PATH_BYTES);
    for (label, d, stroke_width) in [
        ("empty", "".to_owned(), None),
        ("oversized", oversized, None),
        (
            "cubic_bezier",
            "M 0 0 C 0.1 0.2 0.3 0.4 0.5 0.6 Z".to_owned(),
            None,
        ),
        ("arc", "M 0 0 A 0.5 0.5 0 0 1 0.5 0.5 Z".to_owned(), None),
        (
            "open_fill",
            "M -0.5 -0.5 L 0.5 -0.5 L 0.0 0.5".to_owned(),
            None,
        ),
        (
            "out_of_range",
            "M -1.5 0 L 0 0.5 L 0.5 0 Z".to_owned(),
            None,
        ),
        ("stray_comma", "M 0 0, L 0.5 0.5 Z".to_owned(), None),
        (
            "duplicate_comma",
            "M 0,,0 L 0.5 0 L 0 0.5 Z".to_owned(),
            None,
        ),
        ("no_move_first", "L 0.5 0.5 Z".to_owned(), None),
        ("bad_exponent", "M 0 0 L 1e 0 L 0 0.5 Z".to_owned(), None),
        (
            "too_many_subpaths",
            "M -0.5 -0.5 L 0.5 -0.5 L 0 0.5 Z ".repeat(MAX_CUSTOM_SPRITE_SHAPES + 1),
            None,
        ),
        (
            "open_stroke_out_of_bounds",
            "M 0 0 L 2.0 0".to_owned(),
            Some(0.1),
        ),
    ] {
        let sprite = CustomSprite {
            shapes: vec![SpriteShape::Path {
                d,
                stroke_width,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            }],
            tumble_shade: false,
        };
        assert!(
            sprite.validate().is_err(),
            "expected SVG path case {label:?} to fail"
        );
    }
}

#[test]
fn content_hash_changes_on_any_geometry_or_tumble_edit_and_normalizes_negative_zero() {
    let a = CustomSprite {
        tumble_shade: false,
        shapes: vec![SpriteShape::Circle {
            center: [-0.0, 0.0],
            radius: 0.5,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        }],
    };
    let b = CustomSprite {
        tumble_shade: false,
        shapes: vec![SpriteShape::Circle {
            center: [0.0, -0.0],
            radius: 0.5,
            tone: SpriteTone::Own,
            opacity: 1.0,
            cut: false,
        }],
    };
    assert_eq!(a.content_hash(), b.content_hash());

    let c = CustomSprite {
        tumble_shade: true,
        ..a.clone()
    };
    assert_ne!(a.content_hash(), c.content_hash());
}

fn polygon_with_vertices(count: usize, radius: f32) -> SpriteShape {
    let points: Vec<[f32; 2]> = (0..count)
        .map(|i| {
            let a = i as f32 * std::f32::consts::TAU / count as f32;
            [a.cos() * radius, a.sin() * radius]
        })
        .collect();
    SpriteShape::Polygon {
        points,
        tone: SpriteTone::Own,
        opacity: 1.0,
        cut: false,
    }
}

#[test]
fn per_sprite_vertex_complexity_budget_and_shared_raster_cache_work() {
    // 3 * 64 = 192 vertices meets MAX_CUSTOM_SPRITE_TOTAL_VERTICES exactly.
    let at_budget = CustomSprite {
        tumble_shade: false,
        shapes: vec![
            polygon_with_vertices(64, 0.9),
            polygon_with_vertices(64, 0.6),
            polygon_with_vertices(64, 0.3),
        ],
    };
    assert_eq!(
        at_budget.expanded_vertex_count().unwrap(),
        MAX_CUSTOM_SPRITE_TOTAL_VERTICES
    );
    at_budget.validate().unwrap();

    // 192 + 1 circle = 193 vertices exceeds MAX_CUSTOM_SPRITE_TOTAL_VERTICES.
    let mut over_budget = at_budget.clone();
    over_budget.shapes.push(SpriteShape::Circle {
        center: [0.0, 0.0],
        radius: 0.2,
        tone: SpriteTone::Highlight,
        opacity: 1.0,
        cut: false,
    });
    assert!(over_budget.expanded_vertex_count().is_err());
    assert!(over_budget.validate().is_err());

    // Process-wide content-hashed cache returns the exact same Arc allocation across repeated
    // validate() / rasterize_shared() calls without re-rasterizing.
    let first = at_budget.rasterize_shared().unwrap();
    at_budget.validate().unwrap();
    let second = at_budget.rasterize_shared().unwrap();
    assert!(
        std::sync::Arc::ptr_eq(&first, &second),
        "identical sprite definitions must reuse the shared raster cache"
    );
}

#[test]
fn worst_case_sixteen_sprite_theme_budget_rasterizes_cleanly_uncached() {
    // 16 distinct sprites at 64 vertices each = MAX_THEME_CUSTOM_SPRITE_VERTICES (1024).
    let mut total_vertices = 0_usize;
    for i in 0..MAX_CUSTOM_SPRITES {
        let radius = 0.4 + 0.03 * i as f32;
        let sprite = CustomSprite {
            tumble_shade: i.is_multiple_of(2),
            shapes: vec![
                polygon_with_vertices(32, radius),
                SpriteShape::Stroke {
                    points: (0..32)
                        .map(|j| {
                            let a = (j as f32 + i as f32 * 0.1) * std::f32::consts::TAU / 32.0;
                            [a.cos() * radius * 0.85, a.sin() * radius * 0.85]
                        })
                        .collect(),
                    width: 0.08,
                    closed: true,
                    tone: SpriteTone::Rim,
                    opacity: 0.9,
                    cut: false,
                },
            ],
        };
        total_vertices += sprite.expanded_vertex_count().unwrap();
        let raster = sprite.rasterize_uncached_for_test().unwrap();
        assert_eq!(raster.rgba.len(), (64 * 64 * 4) as usize);
    }
    assert_eq!(total_vertices, MAX_THEME_CUSTOM_SPRITE_VERTICES);
}

#[test]
fn fast_path_rasterizer_matches_naive_sixteen_subsample_reference() {
    use crate::appearance::icon_set::ink::Shape;

    fn naive_rasterize(sprite: &CustomSprite) -> Vec<u8> {
        let mut pieces: Vec<(Shape, SpriteTone, f32, bool)> = Vec::new();
        for shape in &sprite.shapes {
            match shape {
                SpriteShape::Polygon {
                    points,
                    tone,
                    opacity,
                    cut,
                } => pieces.push((
                    Shape::Polygon(points.iter().map(|&[x, y]| (x, y)).collect()),
                    *tone,
                    *opacity,
                    *cut,
                )),
                SpriteShape::Path {
                    d,
                    stroke_width,
                    tone,
                    opacity,
                    cut,
                } => {
                    for subpath in parse_svg_path(d).unwrap() {
                        let tuples: Vec<(f32, f32)> =
                            subpath.points.into_iter().map(|[x, y]| (x, y)).collect();
                        let s = if let Some(w) = *stroke_width {
                            Shape::Stroke {
                                points: tuples,
                                half_width: w * 0.5,
                                closed: subpath.closed,
                            }
                        } else {
                            Shape::Polygon(tuples)
                        };
                        pieces.push((s, *tone, *opacity, *cut));
                    }
                }
                SpriteShape::Circle {
                    center,
                    radius,
                    tone,
                    opacity,
                    cut,
                } => pieces.push((
                    Shape::Disc {
                        center: (center[0], center[1]),
                        radius: *radius,
                    },
                    *tone,
                    *opacity,
                    *cut,
                )),
                SpriteShape::Ring {
                    center,
                    radius,
                    width,
                    tone,
                    opacity,
                    cut,
                } => pieces.push((
                    Shape::Ring {
                        center: (center[0], center[1]),
                        radius: *radius,
                        half_width: *width * 0.5,
                    },
                    *tone,
                    *opacity,
                    *cut,
                )),
                SpriteShape::Stroke {
                    points,
                    width,
                    closed,
                    tone,
                    opacity,
                    cut,
                } => pieces.push((
                    Shape::Stroke {
                        points: points.iter().map(|&[x, y]| (x, y)).collect(),
                        half_width: *width * 0.5,
                        closed: *closed,
                    },
                    *tone,
                    *opacity,
                    *cut,
                )),
            }
        }
        let size = CUSTOM_SPRITE_RASTER_SIZE as usize;
        let inner = (size - 2) as f32;
        let step = 1.0 / RASTER_SUBSAMPLES as f32;
        let inv_samples = 1.0 / (RASTER_SUBSAMPLES * RASTER_SUBSAMPLES) as f32;
        let mut rgba = vec![0_u8; size * size * 4];
        for py in 1..(size - 1) {
            for px in 1..(size - 1) {
                let mut sum = [0.0_f32; 4];
                for row in 0..RASTER_SUBSAMPLES {
                    let ty = (row as f32 + 0.5).mul_add(step, py as f32);
                    let y = ((ty - 1.0) / inner) * 2.0 - 1.0;
                    for col in 0..RASTER_SUBSAMPLES {
                        let tx = (col as f32 + 0.5).mul_add(step, px as f32);
                        let x = ((tx - 1.0) / inner) * 2.0 - 1.0;
                        let mut acc = [0.0_f32; 4];
                        for (shape, tone, op, cut) in &pieces {
                            if *op <= 0.0 || !shape.covers(x, y) {
                                continue;
                            }
                            let keep = 1.0 - *op;
                            if *cut {
                                acc = acc.map(|c| c * keep);
                            } else {
                                let w = tone.weights();
                                acc[0] = w[0].mul_add(*op, acc[0] * keep);
                                acc[1] = w[1].mul_add(*op, acc[1] * keep);
                                acc[2] = w[2].mul_add(*op, acc[2] * keep);
                                acc[3] = *op + acc[3] * keep;
                            }
                        }
                        for c in 0..4 {
                            sum[c] += acc[c];
                        }
                    }
                }
                let avg = sum.map(|c| (c * inv_samples).clamp(0.0, 1.0));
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
        rgba
    }

    let concave_star = CustomSprite {
        tumble_shade: true,
        shapes: vec![
            SpriteShape::Polygon {
                points: vec![
                    [0.0, -0.92],
                    [0.24, -0.26],
                    [0.92, -0.22],
                    [0.36, 0.22],
                    [0.58, 0.88],
                    [0.0, 0.48],
                    [-0.58, 0.88],
                    [-0.36, 0.22],
                    [-0.92, -0.22],
                    [-0.24, -0.26],
                ],
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Ring {
                center: [0.0, 0.05],
                radius: 0.44,
                width: 0.14,
                tone: SpriteTone::Highlight,
                opacity: 0.6,
                cut: false,
            },
            SpriteShape::Circle {
                center: [0.0, 0.05],
                radius: 0.19,
                tone: SpriteTone::Own,
                opacity: 0.75,
                cut: true,
            },
        ],
    };

    for (name, sprite) in [
        ("faceted_leaded_diamond", faceted_leaded_diamond()),
        ("slotted_medallion", slotted_medallion()),
        ("svg_chevron_emblem", svg_chevron_emblem()),
        ("concave_star", concave_star),
    ] {
        let fast = sprite.rasterize_uncached_for_test().unwrap().rgba;
        let naive = naive_rasterize(&sprite);
        assert_eq!(fast.len(), naive.len());
        let max_delta = fast
            .iter()
            .zip(&naive)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_delta <= 1,
            "{name} fast-path rasterizer diverged from naive 16-subsample reference by \
             {max_delta}/255 (limit 1/255)"
        );
    }
}
