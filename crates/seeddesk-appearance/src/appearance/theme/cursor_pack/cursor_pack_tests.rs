use super::*;
use crate::appearance::theme::{Icons, Pointer, Theme};

fn triangle_arrow() -> CursorDrawing {
    CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [14.0, 14.0], [6.2, 12.6], [0.0, 20.0]],
            cut: false,
        }],
    }
}

fn pack_with_arrow(arrow: CursorDrawing) -> CursorPack {
    let mut roles = BTreeMap::new();
    roles.insert(CursorRole::Arrow, arrow);
    CursorPack {
        line_style: CursorLineStyle::Round,
        roles,
    }
}

#[test]
fn valid_pack_with_all_shape_kinds_validates_and_round_trips_json() {
    let json = r#"{
        "line_style": "cut",
        "roles": {
            "arrow": {
                "shapes": [
                    { "kind": "path", "d": "M 0 0 L 14 14 L 6.2 12.6 L 0 20 Z" },
                    { "kind": "polygon", "points": [[2.0, 6.0], [5.0, 8.0], [3.0, 11.0]], "cut": true }
                ]
            },
            "text": {
                "hotspot": [10.0, 10.0],
                "shapes": [
                    { "kind": "stroke", "points": [[10.0, 3.0], [10.0, 17.0]], "width": 2.0 },
                    { "kind": "path", "d": "M 7 2 H 13 M 7 18 h 6", "stroke_width": 2.0 }
                ]
            },
            "not_allowed": {
                "shapes": [
                    { "kind": "ring", "center": [0.0, 0.0], "radius": 6.5, "width": 3.0 },
                    { "kind": "stroke", "points": [[-4.0, -4.0], [4.0, 4.0]], "width": 3.0 }
                ]
            },
            "zoom_in": {
                "shapes": [
                    { "kind": "circle", "center": [0.0, 0.0], "radius": 5.5 },
                    { "kind": "stroke", "points": [[4.0, 4.0], [8.5, 8.5]], "width": 3.0 },
                    { "kind": "stroke", "points": [[-3.0, 0.0], [3.0, 0.0]], "width": 2.0, "cut": true },
                    { "kind": "stroke", "points": [[0.0, -3.0], [0.0, 3.0]], "width": 2.0, "cut": true }
                ]
            }
        }
    }"#;

    let pack: CursorPack = serde_json::from_str(json).expect("valid pack parses");
    pack.validate_with_outline(1.5)
        .expect("valid pack validates");

    let serialized = serde_json::to_string(&pack).expect("pack serializes");
    let reparsed: CursorPack = serde_json::from_str(&serialized).expect("pack reparses");
    assert_eq!(reparsed, pack);
    assert_eq!(reparsed.content_hash(), pack.content_hash());

    // Confirm hotspot shifting moved the text stem to x = 0.
    let expanded_text = pack.roles[&CursorRole::Text]
        .expand()
        .expect("text expands");
    assert_eq!(expanded_text.len(), 3);
    assert_eq!(
        expanded_text[0].shape,
        Shape::Stroke {
            points: vec![(0.0, -7.0), (0.0, 7.0)],
            half_width: 1.0,
            closed: false,
        }
    );
    assert_eq!(
        expanded_text[1].shape,
        Shape::Stroke {
            points: vec![(-3.0, -8.0), (3.0, -8.0)],
            half_width: 1.0,
            closed: false,
        }
    );
    assert_eq!(
        expanded_text[2].shape,
        Shape::Stroke {
            points: vec![(-3.0, 8.0), (3.0, 8.0)],
            half_width: 1.0,
            closed: false,
        }
    );
}

#[test]
fn role_aliases_parse_and_duplicate_roles_are_rejected() {
    let aliased = r#"{
        "roles": {
            "default": { "shapes": [{ "kind": "path", "d": "M0 0L14 14L6 12L0 20Z" }] },
            "ew_resize": { "shapes": [{ "kind": "path", "d": "M-10 0L-4 -5V-2H4V-5L10 0L4 5V2H-4V5Z" }] },
            "ns_resize": { "shapes": [{ "kind": "path", "d": "M0 -10L5 -4H2V4H5L0 10L-5 4H-2V-4H-5Z" }] },
            "nwse_resize": { "shapes": [{ "kind": "circle", "center": [0, 0], "radius": 4 }] },
            "nesw_resize": { "shapes": [{ "kind": "circle", "center": [0, 0], "radius": 4 }] }
        }
    }"#;
    let pack: CursorPack = serde_json::from_str(aliased).expect("aliases parse");
    pack.validate().expect("aliased roles validate");
    assert!(pack.roles.contains_key(&CursorRole::Arrow));
    assert!(pack.roles.contains_key(&CursorRole::ResizeHorizontal));
    assert!(pack.roles.contains_key(&CursorRole::ResizeVertical));
    assert!(pack.roles.contains_key(&CursorRole::ResizeNwse));
    assert!(pack.roles.contains_key(&CursorRole::ResizeNesw));

    let duplicate = r#"{
        "roles": {
            "arrow": { "shapes": [{ "kind": "path", "d": "M0 0L14 14L0 20Z" }] },
            "default": { "shapes": [{ "kind": "path", "d": "M0 0L12 12L0 18Z" }] }
        }
    }"#;
    let err = serde_json::from_str::<CursorPack>(duplicate).unwrap_err();
    assert!(err.to_string().contains("duplicate cursor role"));
}

#[test]
fn svg_path_parser_handles_relative_implicit_compact_and_closing_duplicates() {
    let drawing = CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Path {
            d: "m0,0 14,14-7.8-1.4-6.2,7.4 0-20z".into(),
            stroke_width: None,
            cut: false,
        }],
    };
    let pieces = drawing.expand().expect("compact relative path parses");
    assert_eq!(pieces.len(), 1);
    let Shape::Polygon(points) = &pieces[0].shape else {
        panic!("expected polygon");
    };
    assert_eq!(points.len(), 4);
    assert!((points[0].0 - 0.0).abs() < 1e-5 && (points[0].1 - 0.0).abs() < 1e-5);
    assert!((points[1].0 - 14.0).abs() < 1e-5 && (points[1].1 - 14.0).abs() < 1e-5);
    assert!((points[2].0 - 6.2).abs() < 1e-5 && (points[2].1 - 12.6).abs() < 1e-5);
    assert!((points[3].0 - 0.0).abs() < 1e-5 && (points[3].1 - 20.0).abs() < 1e-5);
}

#[test]
fn validation_rejects_huge_coords_reach_and_hotspot_shift_bypasses() {
    // Raw coordinate beyond CURSOR_COORD_MAX.
    let huge = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [100.0, 0.0], [0.0, 100.0]],
            cut: false,
        }],
    });
    assert!(huge.validate().is_err());

    // Raw coordinates inside [-32, 48] but hotspot-relative reach exceeds MAX_CURSOR_REACH.
    let overshifted = pack_with_arrow(CursorDrawing {
        hotspot: [-10.0, -10.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [25.0, 0.0], [0.0, 25.0]],
            cut: false,
        }],
    });
    assert!(overshifted.validate().unwrap_err().contains("cursor box"));

    // Shape alone fits inside +/-28, but outline pushes it past +/-28.
    let outline_push = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [12.0, 12.0], [0.0, 26.0]],
            cut: false,
        }],
    });
    assert!(outline_push.validate_with_outline(1.0).is_ok());
    assert!(outline_push.validate_with_outline(3.0).is_err());

    // DoubleArrow fits at 0 deg (24x20 box), but 45 deg rotation pushes corner past +/-28.
    let mut wide_double = BTreeMap::new();
    wide_double.insert(
        CursorRole::DoubleArrow,
        CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Polygon {
                points: vec![[-22.0, -18.0], [22.0, -18.0], [22.0, 18.0], [-22.0, 18.0]],
                cut: false,
            }],
        },
    );
    let wide_pack = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: wide_double,
    };
    assert!(wide_pack.validate().is_err());
}

#[test]
fn validation_rejects_invisible_zero_area_and_cut_erased_cursors() {
    // Empty shapes list.
    let empty = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: Vec::new(),
    });
    assert!(empty.validate().is_err());

    // Only cut shapes (no primary fill).
    let cut_only = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [10.0, 10.0], [0.0, 14.0]],
            cut: true,
        }],
    });
    assert!(cut_only.validate().unwrap_err().contains("filled"));

    // Collinear zero-area polygon.
    let collinear = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[0.0, 0.0], [5.0, 5.0], [10.0, 10.0]],
            cut: false,
        }],
    });
    assert!(collinear.validate().unwrap_err().contains("positive area"));

    // Tiny invisible arrow below MIN_ARROW_FILL_AREA.
    let tiny_arrow = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Circle {
            center: [0.0, 0.0],
            radius: 1.0,
            cut: false,
        }],
    });
    assert!(tiny_arrow.validate().unwrap_err().contains("primary fill"));

    // Large arrow completely erased by a covering cut polygon.
    let erased_arrow = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Polygon {
                points: vec![[0.0, 0.0], [14.0, 14.0], [6.2, 12.6], [0.0, 20.0]],
                cut: false,
            },
            CursorShape::Polygon {
                points: vec![[-1.0, -1.0], [14.5, -1.0], [14.5, 21.0], [-1.0, 21.0]],
                cut: true,
            },
        ],
    });
    assert!(erased_arrow
        .validate()
        .unwrap_err()
        .contains("primary fill"));
}

#[test]
fn validation_rejects_non_finite_values_and_excessive_counts() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_coord = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Polygon {
                points: vec![[bad, 0.0], [10.0, 10.0], [0.0, 15.0]],
                cut: false,
            }],
        });
        assert!(bad_coord.validate().is_err());

        let bad_hotspot = pack_with_arrow(CursorDrawing {
            hotspot: [bad, 0.0],
            ..triangle_arrow()
        });
        assert!(bad_hotspot.validate().is_err());

        let bad_width = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Stroke {
                points: vec![[0.0, 0.0], [10.0, 10.0]],
                width: bad,
                closed: false,
                cut: false,
            }],
        });
        assert!(bad_width.validate().is_err());

        let bad_radius = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Circle {
                center: [0.0, 0.0],
                radius: bad,
                cut: false,
            }],
        });
        assert!(bad_radius.validate().is_err());
    }

    // Invalid stroke widths and radii.
    for width in [
        0.0,
        -1.0,
        MIN_CURSOR_STROKE_WIDTH - 0.1,
        MAX_CURSOR_STROKE_WIDTH + 0.1,
    ] {
        let pack = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Stroke {
                points: vec![[0.0, 0.0], [10.0, 10.0]],
                width,
                closed: false,
                cut: false,
            }],
        });
        assert!(pack.validate().is_err(), "width={width}");
    }
    for radius in [0.0, -2.0, MIN_CURSOR_RADIUS - 0.1, MAX_CURSOR_RADIUS + 0.1] {
        let pack = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Circle {
                center: [0.0, 0.0],
                radius,
                cut: false,
            }],
        });
        assert!(pack.validate().is_err(), "radius={radius}");
    }

    // Too many shapes in a single role.
    let too_many_shapes = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Circle {
                center: [4.0, 4.0],
                radius: 3.0,
                cut: false,
            };
            MAX_CURSOR_SHAPES + 1
        ],
    });
    assert!(too_many_shapes.validate().is_err());

    // Too many vertices in a single polygon.
    let ring_points: Vec<[f32; 2]> = (0..=MAX_CURSOR_VERTICES)
        .map(|i| {
            let angle = std::f32::consts::TAU * i as f32 / (MAX_CURSOR_VERTICES + 1) as f32;
            [6.0 * angle.cos(), 6.0 * angle.sin()]
        })
        .collect();
    let too_many_verts = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: ring_points,
            cut: false,
        }],
    });
    assert!(too_many_verts.validate().is_err());

    // Total shapes cap across roles (> MAX_CURSOR_PACK_TOTAL_SHAPES).
    let mut roles = BTreeMap::new();
    for role in CursorRole::ALL.iter().take(18) {
        roles.insert(
            *role,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![
                    CursorShape::Polygon {
                        points: vec![[0.0, 0.0], [8.0, 4.0], [0.0, 8.0]],
                        cut: false,
                    };
                    15
                ],
            },
        );
    }
    let too_many_total = CursorPack {
        line_style: CursorLineStyle::Round,
        roles,
    };
    assert!(too_many_total.validate().unwrap_err().contains("in total"));
}

#[test]
fn validation_rejects_bad_svg_path_syntax_and_unsupported_commands() {
    let bad_paths = [
        "",
        "   ",
        "L 0 0 L 10 10 Z",            // missing initial M
        "M 0 0 C 2 2 4 4 10 10 Z",    // unsupported cubic curve
        "M 0 0 Q 5 5 10 10 Z",        // unsupported quadratic curve
        "M 0 0 A 5 5 0 0 1 10 10 Z",  // unsupported arc
        "M 0 0 L 10 0 L 10 10",       // unclosed without stroke_width
        "M 0 0 L 10 0 Z",             // only 2 vertices
        "M 0 0,, 10 10 0 10 Z",       // double comma
        "M 0 0 L 10 0, L 10 10 Z",    // stray comma before command
        "M 0 0 L 10 0 L 10 10 Z 5 5", // coordinates after Z without command
        "M 0 0 L 1e+ 0 L 0 10 Z",     // malformed exponent
        "M 0 0 L 10 0 L 10 10 Z @",   // trailing garbage
        "M 0 0 L 99 0 L 0 99 Z",      // out of bounds coordinate
    ];
    for d in bad_paths {
        let pack = pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Path {
                d: d.into(),
                stroke_width: None,
                cut: false,
            }],
        });
        assert!(pack.validate().is_err(), "expected error for path {d:?}");
    }

    // Oversized path string (> MAX_CURSOR_PATH_BYTES).
    let padded = format!("M 0 0 L 10 0 L 0 10 Z{}", " ".repeat(MAX_CURSOR_PATH_BYTES));
    let pack = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Path {
            d: padded,
            stroke_width: None,
            cut: false,
        }],
    });
    assert!(pack.validate().unwrap_err().contains("exceeds"));

    // Path expanding past MAX_CURSOR_SHAPES subpaths.
    let many_subpaths = "M 0 0 L 4 0 L 0 4 Z ".repeat(MAX_CURSOR_SHAPES + 1);
    let pack = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Path {
            d: many_subpaths,
            stroke_width: None,
            cut: false,
        }],
    });
    assert!(pack.validate().is_err());
}

#[test]
fn content_hash_is_stable_normalizes_negative_zero_and_distinguishes_changes() {
    let base = pack_with_arrow(triangle_arrow());
    let neg_zero = pack_with_arrow(CursorDrawing {
        hotspot: [-0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[-0.0, -0.0], [14.0, 14.0], [6.2, 12.6], [0.0, 20.0]],
            cut: false,
        }],
    });
    assert_eq!(base.content_hash(), neg_zero.content_hash());

    let mut cut_style = base.clone();
    cut_style.line_style = CursorLineStyle::Cut;
    assert_ne!(base.content_hash(), cut_style.content_hash());

    let mut moved_vertex = base.clone();
    if let CursorShape::Polygon { points, .. } = &mut moved_vertex
        .roles
        .get_mut(&CursorRole::Arrow)
        .unwrap()
        .shapes[0]
    {
        points[1][0] = 14.5;
    }
    assert_ne!(base.content_hash(), moved_vertex.content_hash());

    let mut shifted_hotspot = base.clone();
    shifted_hotspot
        .roles
        .get_mut(&CursorRole::Arrow)
        .unwrap()
        .hotspot = [1.0, 0.0];
    assert_ne!(base.content_hash(), shifted_hotspot.content_hash());
}

#[test]
fn theme_parse_validates_pointer_pack_and_omits_pack_when_none() {
    let original = Theme::original();
    assert!(original.icons.pointer.pack.is_none());
    let serialized = serde_json::to_value(&original).expect("original serializes");
    assert!(
        serialized["icons"]["pointer"].get("pack").is_none(),
        "original must omit icons.pointer.pack when None"
    );

    let mut themed = original;
    themed.icons.pointer.pack = Some(pack_with_arrow(triangle_arrow()));
    let json = serde_json::to_string(&themed).expect("themed serializes");
    let parsed = Theme::parse(&json).expect("theme with valid cursor pack parses");
    assert_eq!(parsed.icons.pointer.pack, themed.icons.pointer.pack);

    // Invalid pack is rejected by Icons::validate and Theme::parse.
    let mut bad_icons = Icons::ORIGINAL;
    bad_icons.pointer = Pointer {
        pack: Some(pack_with_arrow(CursorDrawing {
            hotspot: [0.0, 0.0],
            shapes: vec![CursorShape::Polygon {
                points: vec![[0.0, 0.0], [45.0, 0.0], [0.0, 45.0]],
                cut: false,
            }],
        })),
        ..Pointer::ORIGINAL
    };
    assert!(bad_icons.validate().is_err());

    let mut bad_theme = Theme::original();
    bad_theme.icons = bad_icons;
    let bad_json = serde_json::to_string(&bad_theme).expect("bad theme serializes");
    assert!(Theme::parse(&bad_json).is_err());

    // Published round-trips cleanly AND preserves icons.pointer.pack atomically.
    let published_original = crate::appearance::theme::Published::of(&Default::default());
    let bytes = published_original.to_bytes().expect("published encodes");
    assert_eq!(
        crate::appearance::theme::Published::read(&bytes).expect("published reads"),
        published_original
    );
    let mut with_pack = published_original.clone();
    let expected_pack = pack_with_arrow(triangle_arrow());
    with_pack.theme.icons.pointer.pack = Some(expected_pack.clone());
    let with_pack_bytes = with_pack.to_bytes().expect("published with pack encodes");
    let read_back = crate::appearance::theme::Published::read(&with_pack_bytes)
        .expect("published document carrying icons.pointer.pack reads");
    assert_eq!(read_back.theme.icons.pointer.pack, Some(expected_pack));
}

#[test]
fn validation_rejects_wide_bars_and_post_penning_blowups() {
    // 50 px wide bar fits +/-28 reach from origin, but its total width exceeds MAX_CURSOR_REACH
    // (which would exceed MAX_CURSOR_EXTENT = 256 at 9x scale).
    let wide_bar = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[-25.0, -2.0], [25.0, -2.0], [25.0, 2.0], [-25.0, 2.0]],
            cut: false,
        }],
    });
    assert!(wide_bar
        .validate()
        .unwrap_err()
        .contains("total size limit"));

    let tall_bar = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[-2.0, -25.0], [2.0, -25.0], [2.0, 25.0], [-2.0, 25.0]],
            cut: false,
        }],
    });
    assert!(tall_bar
        .validate()
        .unwrap_err()
        .contains("total size limit"));

    // 64-point polyline stroke under Cut penning expands into 63 swept octagons (~630 vertices),
    // exceeding MAX_CURSOR_STYLED_VERTICES.
    let zigzag_points: Vec<[f32; 2]> = (0..MAX_CURSOR_VERTICES)
        .map(|i| {
            let x = if i % 2 == 0 { 0.0 } else { 8.0 };
            let y = (i as f32) * 0.3;
            [x, y]
        })
        .collect();
    let pen_vertex_blowup = CursorPack {
        line_style: CursorLineStyle::Cut,
        roles: BTreeMap::from([(
            CursorRole::Arrow,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![CursorShape::Stroke {
                    points: zigzag_points,
                    width: 2.0,
                    closed: false,
                    cut: false,
                }],
            },
        )]),
    };
    assert!(pen_vertex_blowup.validate().unwrap_err().contains("limit"));

    // 24 four-point strokes under Cut penning expand into 72 polygons (> MAX_CURSOR_STYLED_SHAPES).
    let pen_shape_blowup = CursorPack {
        line_style: CursorLineStyle::Square,
        roles: BTreeMap::from([(
            CursorRole::Arrow,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![
                    CursorShape::Stroke {
                        points: vec![[0.0, 0.0], [4.0, 2.0], [2.0, 6.0], [6.0, 8.0]],
                        width: 2.0,
                        closed: false,
                        cut: false,
                    };
                    24
                ],
            },
        )]),
    };
    assert!(pen_shape_blowup
        .validate()
        .unwrap_err()
        .contains("styled shapes"));
}

#[test]
fn validation_rejects_composed_move_erasure_and_badge_interference() {
    // DoubleArrow with cuts above and below its horizontal bar passes on its own, but rotating
    // and crossing it for Move places each cut squarely over the orthogonal arm, erasing Move.
    let hostile_double_arrow = CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Polygon {
                points: vec![[-10.0, -2.0], [10.0, -2.0], [10.0, 2.0], [-10.0, 2.0]],
                cut: false,
            },
            CursorShape::Polygon {
                points: vec![[-10.0, 2.1], [10.0, 2.1], [10.0, 10.5], [-10.0, 10.5]],
                cut: true,
            },
            CursorShape::Polygon {
                points: vec![[-10.0, -10.5], [10.0, -10.5], [10.0, -2.1], [-10.0, -2.1]],
                cut: true,
            },
            CursorShape::Polygon {
                points: vec![[-2.1, -2.1], [2.1, -2.1], [2.1, 2.1], [-2.1, 2.1]],
                cut: true,
            },
        ],
    };
    let derived_move_erased = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: BTreeMap::from([(CursorRole::DoubleArrow, hostile_double_arrow.clone())]),
    };
    let err = derived_move_erased.validate().unwrap_err();
    assert!(
        err.contains("move (derived from double_arrow)"),
        "expected derived move refusal, got: {err}"
    );

    // Supplying an explicit valid `move` override skips Move derivation, so validation passes.
    let with_explicit_move = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: BTreeMap::from([
            (CursorRole::DoubleArrow, hostile_double_arrow),
            (
                CursorRole::Move,
                CursorDrawing {
                    hotspot: [0.0, 0.0],
                    shapes: vec![CursorShape::Circle {
                        center: [0.0, 0.0],
                        radius: 6.0,
                        cut: false,
                    }],
                },
            ),
        ]),
    };
    with_explicit_move
        .validate()
        .expect("explicit Move override avoids derived Move erasure");

    // Arrow cutout placed over the action-badge zone (18.5, 18.5) must be rejected when badged
    // roles inherit standard badge composition.
    let badge_erasing_arrow = CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Polygon {
                points: vec![[0.0, 0.0], [14.0, 14.0], [6.2, 12.6], [0.0, 20.0]],
                cut: false,
            },
            CursorShape::Polygon {
                points: vec![[14.0, 14.0], [23.0, 14.0], [23.0, 23.0], [14.0, 23.0]],
                cut: true,
            },
        ],
    };
    assert!(pack_with_arrow(badge_erasing_arrow.clone())
        .validate()
        .unwrap_err()
        .contains("action badge region"));

    // Arrow primary fill swallowing the action-badge core must also be rejected.
    let badge_swallowing_arrow = CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Polygon {
                points: vec![[0.0, 0.0], [14.0, 14.0], [6.2, 12.6], [0.0, 20.0]],
                cut: false,
            },
            CursorShape::Polygon {
                points: vec![[15.0, 15.0], [22.0, 15.0], [22.0, 22.0], [15.0, 22.0]],
                cut: false,
            },
        ],
    };
    assert!(pack_with_arrow(badge_swallowing_arrow)
        .validate()
        .unwrap_err()
        .contains("action badge core"));

    // Overriding all 6 badged roles explicitly opts out of standard badge composition.
    let mut all_badged = BTreeMap::from([(CursorRole::Arrow, badge_erasing_arrow)]);
    for role in BADGED_ROLES {
        all_badged.insert(role, triangle_arrow());
    }
    let explicit_badges_pack = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: all_badged,
    };
    explicit_badges_pack
        .validate()
        .expect("explicit badged roles do not compose with standard badges");
}

#[test]
fn validation_rejects_subpixel_sliver_gaming_at_1x() {
    // Two 0.0002 x 22 px slivers placed right on x = 0.25 and x = 0.75 previously gamed a
    // single-sample 0.5 px grid while drawing 0 pixels at 1x.
    let half_px_slivers = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![
            CursorShape::Polygon {
                points: vec![[0.2499, 0.0], [0.2501, 0.0], [0.2501, 22.0], [0.2499, 22.0]],
                cut: false,
            },
            CursorShape::Polygon {
                points: vec![[0.7499, 0.0], [0.7501, 0.0], [0.7501, 22.0], [0.7499, 22.0]],
                cut: false,
            },
        ],
    });
    assert!(half_px_slivers.validate().is_err());

    // Even four 0.0002 x 22 px slivers placed on every 4x4 subpixel column (0.125..0.875)
    // fail analytic area and minimum polygon area checks.
    let four_col_slivers = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: [0.125_f32, 0.375, 0.625, 0.875]
            .into_iter()
            .map(|x| CursorShape::Polygon {
                points: vec![
                    [x - 0.0001, 0.0],
                    [x + 0.0001, 0.0],
                    [x + 0.0001, 22.0],
                    [x - 0.0001, 22.0],
                ],
                cut: false,
            })
            .collect(),
    });
    assert!(four_col_slivers.validate().is_err());

    // Thin 0.2 px strips (each > 0.25 sq px individually, total area > 16 sq px) placed one per
    // pixel column still hit only 4/16 subsamples per pixel at 1x and fail 1x pixel coverage.
    let sparse_strips = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: (0..4)
            .map(|col| {
                let x = col as f32 + 0.125;
                CursorShape::Polygon {
                    points: vec![
                        [x - 0.1, 0.0],
                        [x + 0.1, 0.0],
                        [x + 0.1, 21.0],
                        [x - 0.1, 21.0],
                    ],
                    cut: false,
                }
            })
            .collect(),
    });
    assert!(sparse_strips
        .validate()
        .unwrap_err()
        .contains("visible 1x pixels"));
}

#[test]
fn validation_rejects_off_hotspot_cursors_and_accepts_open_center_crosshair() {
    // Arrow wholly detached from (0, 0) (at x=5..14, y=5..14 -> distance > 7 px > 3 px cap).
    let off_hotspot_arrow = pack_with_arrow(CursorDrawing {
        hotspot: [0.0, 0.0],
        shapes: vec![CursorShape::Polygon {
            points: vec![[5.0, 5.0], [14.0, 5.0], [14.0, 14.0], [5.0, 14.0]],
            cut: false,
        }],
    });
    assert!(off_hotspot_arrow
        .validate()
        .unwrap_err()
        .contains("hotspot"));

    // Crosshair detached beyond MAX_ROLE_HOTSPOT_DISTANCE (6 px).
    let off_hotspot_crosshair = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: BTreeMap::from([(
            CursorRole::Crosshair,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![CursorShape::Polygon {
                    points: vec![[8.0, -2.0], [14.0, -2.0], [14.0, 2.0], [8.0, 2.0]],
                    cut: false,
                }],
            },
        )]),
    };
    assert!(off_hotspot_crosshair
        .validate()
        .unwrap_err()
        .contains("hotspot"));

    // Open-center crosshair with inner diamond tips at +/-3.4 px passes.
    let open_crosshair = CursorPack {
        line_style: CursorLineStyle::Cut,
        roles: BTreeMap::from([(
            CursorRole::Crosshair,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![
                    CursorShape::Polygon {
                        points: vec![[-10.2, 0.0], [-6.2, -1.7], [-3.4, 0.0], [-6.2, 1.7]],
                        cut: false,
                    },
                    CursorShape::Polygon {
                        points: vec![[10.2, 0.0], [6.2, -1.7], [3.4, 0.0], [6.2, 1.7]],
                        cut: false,
                    },
                    CursorShape::Polygon {
                        points: vec![[0.0, -10.2], [-1.7, -6.2], [0.0, -3.4], [1.7, -6.2]],
                        cut: false,
                    },
                    CursorShape::Polygon {
                        points: vec![[0.0, 10.2], [-1.7, 6.2], [0.0, 3.4], [1.7, 6.2]],
                        cut: false,
                    },
                ],
            },
        )]),
    };
    open_crosshair
        .validate_with_outline(1.5)
        .expect("open-center crosshair within 6 px hotspot radius validates");
}

#[test]
fn published_read_preserves_repository_theme_pack_atomically_and_drops_malformed() {
    use crate::appearance::theme::Published;

    let expected_pack = pack_with_arrow(triangle_arrow());
    let mut repo_theme = Theme::original();
    repo_theme.name = "repository:custom:cursor-pack-test".into();
    repo_theme.icons.pointer.pack = Some(expected_pack.clone());
    let published = Published {
        accent: Default::default(),
        theme: repo_theme,
    };
    let bytes = published.to_bytes().expect("repository published encodes");
    let read = Published::read(&bytes).expect("repository published reads");
    assert_eq!(
        read.theme.icons.pointer.pack,
        Some(expected_pack),
        "Published::read must preserve valid icons.pointer.pack for unknown/repository themes"
    );

    // Malformed / future-schema pack is dropped gracefully without refusing the whole theme.
    let mut malformed: serde_json::Value =
        serde_json::from_slice(&bytes).expect("published JSON decodes");
    malformed["theme"]["icons"]["pointer"]["pack"] = serde_json::json!({
        "roles": {
            "arrow": {
                "shapes": [{ "kind": "future_bezier_curve", "points": [[0, 0], [10, 10]] }]
            }
        }
    });
    let dropped_unknown_kind =
        Published::read(&serde_json::to_vec(&malformed).expect("re-encodes"))
            .expect("malformed pack must drop gracefully rather than failing the theme");
    assert!(dropped_unknown_kind.theme.icons.pointer.pack.is_none());

    // Invalid (out-of-bounds) pack is also dropped gracefully while keeping the rest of the theme.
    malformed["theme"]["icons"]["pointer"]["pack"] = serde_json::json!({
        "roles": {
            "arrow": {
                "shapes": [{ "kind": "polygon", "points": [[-25.0, -2.0], [25.0, -2.0], [25.0, 2.0], [-25.0, 2.0]] }]
            }
        }
    });
    let dropped_invalid = Published::read(&serde_json::to_vec(&malformed).expect("re-encodes"))
        .expect("out-of-bounds pack must drop gracefully");
    assert!(dropped_invalid.theme.icons.pointer.pack.is_none());
}
