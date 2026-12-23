use seeddesk_scene::{
    ColorRgba, FillRule, StrokeCap, StrokeJoin, VectorFill, VectorPathCommand, VectorStroke,
    Vertex3D,
};

use super::*;
use crate::atlas::TextureAtlas;

fn mv(x: f32, y: f32) -> VectorPathCommand {
    VectorPathCommand::MoveTo { x, y }
}

fn ln(x: f32, y: f32) -> VectorPathCommand {
    VectorPathCommand::LineTo { x, y }
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<VectorPathCommand> {
    vec![
        mv(x0, y0),
        ln(x1, y0),
        ln(x1, y1),
        ln(x0, y1),
        VectorPathCommand::Close,
    ]
}

const RED: ColorRgba = ColorRgba([1.0, 0.0, 0.0, 1.0]);
const BLUE: ColorRgba = ColorRgba([0.0, 0.0, 1.0, 1.0]);

/// The pixel of `raster` covering path-space pixel `(x, y)` at scale 1.
fn path_pixel(raster: &RasterizedVector, x: i32, y: i32) -> [u8; 4] {
    let origin = raster.layout.device_origin;
    raster.pixel((x - origin[0]) as u32, (y - origin[1]) as u32)
}

fn stroke(width: f32, cap: StrokeCap, join: StrokeJoin) -> VectorStroke {
    VectorStroke {
        color: ColorRgba::BLACK,
        width,
        cap,
        join,
        miter_limit: 4.0,
    }
}

#[test]
fn even_odd_leaves_the_inner_square_transparent_and_non_zero_fills_it() {
    let mut commands = rect(0.0, 0.0, 40.0, 40.0);
    commands.extend(rect(10.0, 10.0, 30.0, 30.0));
    let request = VectorRasterRequest::new(&commands).with_fill(VectorFill::Solid(RED));

    let non_zero = rasterize_vector_path(&request.with_fill_rule(FillRule::NonZero)).unwrap();
    let even_odd = rasterize_vector_path(&request.with_fill_rule(FillRule::EvenOdd)).unwrap();
    assert_eq!((non_zero.width(), non_zero.height()), (40, 40));
    assert_eq!(non_zero.layout.device_origin, [0, 0]);
    assert_eq!(non_zero.pixels.len(), 40 * 40 * 4);

    assert_eq!(non_zero.pixel(20, 20), [255, 0, 0, 255]);
    assert_eq!(even_odd.pixel(20, 20), [0, 0, 0, 0]);
    assert_eq!(non_zero.pixel(5, 5), [255, 0, 0, 255]);
    assert_eq!(even_odd.pixel(5, 5), [255, 0, 0, 255]);
}

#[test]
fn a_linear_gradient_ramps_from_its_start_colour_to_its_end_colour() {
    let commands = rect(0.0, 0.0, 100.0, 10.0);
    let request = VectorRasterRequest::new(&commands).with_fill(VectorFill::LinearGradient {
        start: [0.0, 5.0],
        end: [100.0, 5.0],
        from: RED,
        to: BLUE,
    });
    let raster = rasterize_vector_path(&request).unwrap();
    let row: Vec<[u8; 4]> = (0..100).map(|x| raster.pixel(x, 5)).collect();
    assert!(row[1][0] > 240 && row[1][2] < 15, "start {:?}", row[1]);
    assert!(row[98][0] < 15 && row[98][2] > 240, "end {:?}", row[98]);
    for pair in row.windows(2) {
        assert!(pair[1][0] <= pair[0][0], "red rises: {pair:?}");
        assert!(pair[1][2] >= pair[0][2], "blue falls: {pair:?}");
        assert_eq!(pair[1][3], 255);
    }
}

#[test]
fn a_radial_gradient_is_its_inner_colour_at_the_centre_and_its_outer_colour_at_the_edge() {
    let commands = rect(0.0, 0.0, 64.0, 64.0);
    let request = VectorRasterRequest::new(&commands).with_fill(VectorFill::RadialGradient {
        center: [32.0, 32.0],
        radius: 32.0,
        from: ColorRgba::WHITE,
        to: ColorRgba::BLACK,
    });
    let raster = rasterize_vector_path(&request).unwrap();
    let centre = raster.pixel(32, 32);
    let edge = raster.pixel(62, 32);
    assert!(centre[0] > 240, "centre {centre:?}");
    assert!(edge[0] < 30, "edge {edge:?}");
    assert!(raster.pixel(48, 32)[0] < centre[0] && raster.pixel(48, 32)[0] > edge[0]);
}

#[test]
fn stroke_caps_reach_past_the_line_end_as_their_shape_says() {
    let commands = vec![mv(20.0, 20.0), ln(60.0, 20.0)];
    let raster = |cap| {
        let request =
            VectorRasterRequest::new(&commands).with_stroke(stroke(10.0, cap, StrokeJoin::Round));
        rasterize_vector_path(&request).unwrap()
    };
    let (butt, round, square) = (
        raster(StrokeCap::Butt),
        raster(StrokeCap::Round),
        raster(StrokeCap::Square),
    );
    // Inside the line, every cap paints.
    for r in [&butt, &round, &square] {
        assert!(path_pixel(r, 40, 20)[3] > 250);
    }
    // Just before the line's start: round and square caps paint, butt does not.
    assert!(path_pixel(&butt, 17, 20)[3] < 30);
    assert!(path_pixel(&round, 17, 20)[3] > 200);
    assert!(path_pixel(&square, 17, 20)[3] > 200);
    // The cap's outer corner: only the square cap reaches it.
    assert!(path_pixel(&butt, 15, 15)[3] < 30);
    assert!(path_pixel(&round, 15, 15)[3] < 30);
    assert!(path_pixel(&square, 15, 15)[3] > 200);
    // Square caps reach √2 × half the width for the tile's bounds.
    assert!(square.width() > round.width());
}

#[test]
fn stroke_joins_fill_the_outer_corner_as_their_shape_says() {
    let commands = vec![mv(10.0, 40.0), ln(40.0, 40.0), ln(40.0, 10.0)];
    let raster = |join| {
        let request =
            VectorRasterRequest::new(&commands).with_stroke(stroke(20.0, StrokeCap::Butt, join));
        rasterize_vector_path(&request).unwrap()
    };
    let (miter, bevel, round) = (
        raster(StrokeJoin::Miter),
        raster(StrokeJoin::Bevel),
        raster(StrokeJoin::Round),
    );
    for r in [&miter, &bevel, &round] {
        assert!(path_pixel(r, 44, 44)[3] > 200);
    }
    // Inside the round join's arc but beyond the bevel's cut.
    assert!(path_pixel(&miter, 46, 46)[3] > 200);
    assert!(path_pixel(&round, 46, 46)[3] > 200);
    assert!(path_pixel(&bevel, 46, 46)[3] < 30);
    // Near the miter's tip only the miter reaches.
    assert!(path_pixel(&miter, 48, 48)[3] > 200);
    assert!(path_pixel(&round, 48, 48)[3] < 30);
    assert!(path_pixel(&bevel, 48, 48)[3] < 30);
}

#[test]
fn the_tile_is_tight_around_a_fill_and_widened_by_a_stroke_and_its_miter_reach() {
    let commands = rect(10.0, 10.0, 30.0, 30.0);
    let fill = rasterize_vector_path(
        &VectorRasterRequest::new(&commands).with_fill(VectorFill::Solid(RED)),
    )
    .unwrap();
    assert_eq!(fill.layout.device_origin, [10, 10]);
    assert_eq!((fill.width(), fill.height()), (20, 20));
    assert!(fill.pixels.chunks(4).all(|p| p == [255, 0, 0, 255]));

    // Half the 10-unit width, times the miter limit of 4.
    let stroked = vector_tile_layout(&VectorRasterRequest::new(&commands).with_stroke(stroke(
        10.0,
        StrokeCap::Butt,
        StrokeJoin::Miter,
    )))
    .unwrap();
    assert_eq!(stroked.device_origin, [-10, -10]);
    assert_eq!((stroked.width, stroked.height), (60, 60));
    let bevelled = vector_tile_layout(&VectorRasterRequest::new(&commands).with_stroke(stroke(
        10.0,
        StrokeCap::Butt,
        StrokeJoin::Bevel,
    )))
    .unwrap();
    assert_eq!(bevelled.device_origin, [5, 5]);
    assert_eq!((bevelled.width, bevelled.height), (30, 30));
}

#[test]
fn hidpi_scale_doubles_the_tile_and_is_clamped_to_a_safe_range() {
    let commands = rect(0.0, 0.0, 10.0, 10.0);
    let request = VectorRasterRequest::new(&commands).with_fill(VectorFill::Solid(RED));
    let one = rasterize_vector_path(&request).unwrap();
    let two = rasterize_vector_path(&request.with_scale(2.0)).unwrap();
    assert_eq!((one.width(), one.height()), (10, 10));
    assert_eq!((two.width(), two.height()), (20, 20));
    assert_eq!(two.layout.scale, 2.0);
    assert_eq!(two.layout.scale_percent, 200);
    assert!(two.pixels.chunks(4).all(|p| p == [255, 0, 0, 255]));

    assert_eq!(quantize_vector_scale(f32::NAN), 1.0);
    assert_eq!(quantize_vector_scale(f32::INFINITY), MAX_VECTOR_SCALE);
    assert_eq!(quantize_vector_scale(-3.0), MIN_VECTOR_SCALE);
    assert_eq!(quantize_vector_scale(1.254), 1.25);
    let huge = vector_tile_layout(&request.with_scale(1e9)).unwrap();
    assert_eq!((huge.width, huge.height), (160, 160));
}

#[test]
fn a_path_too_large_for_one_tile_is_drawn_at_a_smaller_scale() {
    let commands = rect(0.0, 0.0, 1000.0, 500.0);
    let request = VectorRasterRequest::new(&commands)
        .with_fill(VectorFill::Solid(RED))
        .with_scale(4.0);
    let layout = vector_tile_layout(&request).unwrap();
    assert!(layout.width <= MAX_VECTOR_TILE_DIMENSION);
    assert!(layout.width >= MAX_VECTOR_TILE_DIMENSION - 4);
    assert!(layout.height <= MAX_VECTOR_TILE_DIMENSION / 2 + 2);
    assert!(layout.scale < 4.0 && layout.scale > 2.0);
    assert_eq!(layout.scale_percent, 400);
}

#[test]
fn degenerate_non_finite_and_unpainted_paths_are_refused() {
    let fill = VectorFill::Solid(RED);
    let refuse = |commands: &[VectorPathCommand], fill: Option<VectorFill>| {
        let mut request = VectorRasterRequest::new(commands);
        request.fill = fill;
        assert!(rasterize_vector_path(&request).is_err(), "{commands:?}");
    };
    refuse(&[], Some(fill));
    refuse(&[ln(1.0, 1.0), ln(5.0, 5.0)], Some(fill));
    refuse(&[mv(0.0, 0.0), ln(f32::NAN, 1.0), ln(5.0, 5.0)], Some(fill));
    refuse(
        &[mv(0.0, 0.0), ln(f32::INFINITY, 1.0), ln(5.0, 5.0)],
        Some(fill),
    );
    // A line has no area to fill.
    refuse(&[mv(0.0, 0.0), ln(10.0, 0.0)], Some(fill));
    refuse(&rect(0.0, 0.0, 4.0, 4.0), None);
    let line = [mv(0.0, 0.0), ln(10.0, 0.0)];
    let invisible = VectorRasterRequest::new(&line).with_stroke(stroke(
        0.0,
        StrokeCap::Butt,
        StrokeJoin::Miter,
    ));
    assert!(rasterize_vector_path(&invisible).is_err());
    let nan_stroke = VectorRasterRequest::new(&line).with_stroke(stroke(
        f32::NAN,
        StrokeCap::Butt,
        StrokeJoin::Miter,
    ));
    assert!(rasterize_vector_path(&nan_stroke).is_err());
    // Small, but too far from the origin for single precision to resolve.
    let far = rect(5e7, 5e7, 5e7 + 64.0, 5e7 + 64.0);
    let far_request = VectorRasterRequest::new(&far).with_fill(fill);
    assert!(rasterize_vector_path(&far_request).is_err());
}

#[test]
fn the_atlas_serves_a_repeated_vector_without_rasterising_it_again() {
    let mut atlas = TextureAtlas::with_config(256, 256 * 256 * 4 * 4);
    let mut stats = VectorCacheStats::default();
    let commands = rect(0.0, 0.0, 24.0, 16.0);
    let request = VectorRasterRequest::new(&commands)
        .with_fill(VectorFill::Solid(RED))
        .with_stroke(stroke(2.0, StrokeCap::Round, StrokeJoin::Round));

    let first = rasterize_and_cache_vector(&mut atlas, &request, &mut stats).unwrap();
    assert!(!first.hit);
    assert_eq!(stats, VectorCacheStats { hits: 0, misses: 1 });
    assert_eq!(atlas.pending_dirty_upload_count(), 1);

    let raster = rasterize_vector_path(&request).unwrap();
    let (page, page_width, _) = atlas.page_pixels(first.region.page).unwrap();
    for y in 0..raster.height() {
        let at = ((first.region.y + y) * page_width + first.region.x) as usize * 4;
        let row = &page[at..at + raster.width() as usize * 4];
        let start = (y * raster.width()) as usize * 4;
        assert_eq!(
            row,
            &raster.pixels[start..start + raster.width() as usize * 4]
        );
    }

    let second = rasterize_and_cache_vector(&mut atlas, &request, &mut stats).unwrap();
    assert!(second.hit);
    assert_eq!(second.region, first.region);
    assert_eq!(second.key, first.key);
    assert_eq!(stats, VectorCacheStats { hits: 1, misses: 1 });
    // No second rasterisation, so no second upload.
    assert_eq!(atlas.pending_dirty_upload_count(), 1);

    // Nearby scales share the quantized key; another scale is another tile.
    let near =
        rasterize_and_cache_vector(&mut atlas, &request.with_scale(1.001), &mut stats).unwrap();
    assert!(near.hit);
    let double =
        rasterize_and_cache_vector(&mut atlas, &request.with_scale(2.0), &mut stats).unwrap();
    assert!(!double.hit);
    assert_ne!(double.key, first.key);
    let even_odd = rasterize_and_cache_vector(
        &mut atlas,
        &request.with_fill_rule(FillRule::EvenOdd),
        &mut stats,
    )
    .unwrap();
    assert!(!even_odd.hit);
    assert_eq!(stats, VectorCacheStats { hits: 2, misses: 3 });
}

fn parse(d: &str) -> Vec<VectorPathCommand> {
    parse_svg_path_data(d, &AssetDecodeBudgets::default()).unwrap()
}

fn last(d: &str) -> VectorPathCommand {
    *parse(d).last().unwrap()
}

#[test]
fn every_svg_line_command_parses_to_absolute_coordinates() {
    assert_eq!(last("M10 20 L30 40"), ln(30.0, 40.0));
    assert_eq!(last("M10 20 l30 40"), ln(40.0, 60.0));
    assert_eq!(last("M10 20 H50"), ln(50.0, 20.0));
    assert_eq!(last("M10 20 h5"), ln(15.0, 20.0));
    assert_eq!(last("M10 20 V50"), ln(10.0, 50.0));
    assert_eq!(last("M10 20 v5"), ln(10.0, 25.0));
    assert_eq!(last("M10 20 m5 5 l1 1"), ln(16.0, 26.0));
    assert_eq!(parse("M10 20")[0], mv(10.0, 20.0));
    assert_eq!(last("M0 0 L10 0 L10 10 Z"), VectorPathCommand::Close);
    assert_eq!(last("M0 0 l10 0 l0 10 z"), VectorPathCommand::Close);
    // After a close, relative commands start from the subpath's start.
    assert_eq!(last("M2 3 l10 0 l0 10 z l5 5"), ln(7.0, 8.0));
}

#[test]
fn every_svg_curve_command_parses_to_absolute_curves() {
    let cubic = |x1, y1, x2, y2, x, y| VectorPathCommand::CubicTo {
        x1,
        y1,
        x2,
        y2,
        x,
        y,
    };
    let quad = |x1, y1, x, y| VectorPathCommand::QuadTo { x1, y1, x, y };
    assert_eq!(
        last("M0 0 C10 0 20 10 20 20"),
        cubic(10.0, 0.0, 20.0, 10.0, 20.0, 20.0)
    );
    assert_eq!(
        last("M5 5 c10 0 20 10 20 20"),
        cubic(15.0, 5.0, 25.0, 15.0, 25.0, 25.0)
    );
    // S reflects the previous second control point about the current point.
    assert_eq!(
        last("M0 0 C10 0 20 10 20 20 S30 40 40 40"),
        cubic(20.0, 30.0, 30.0, 40.0, 40.0, 40.0)
    );
    assert_eq!(
        last("M0 0 C10 0 20 10 20 20 s10 20 20 20"),
        cubic(20.0, 30.0, 30.0, 40.0, 40.0, 40.0)
    );
    assert_eq!(last("M0 0 Q10 0 10 10"), quad(10.0, 0.0, 10.0, 10.0));
    assert_eq!(last("M0 0 q10 0 10 10"), quad(10.0, 0.0, 10.0, 10.0));
    // T reflects the previous control point the same way.
    assert_eq!(
        last("M0 0 Q10 0 10 10 T10 30"),
        quad(10.0, 20.0, 10.0, 30.0)
    );
    assert_eq!(last("M0 0 Q10 0 10 10 t0 20"), quad(10.0, 20.0, 10.0, 30.0));
}

#[test]
fn svg_arcs_become_cubic_curves_on_the_true_ellipse() {
    let budgets = AssetDecodeBudgets::default();
    for d in ["M0 0 A10 10 0 0 1 20 0", "M0 0 a10 10 0 0 1 20 0"] {
        let commands = parse(d);
        assert!(commands[1..]
            .iter()
            .all(|c| matches!(c, VectorPathCommand::CubicTo { .. })));
        let VectorPathCommand::CubicTo { x, y, .. } = *commands.last().unwrap() else {
            unreachable!();
        };
        assert!((x - 20.0).abs() < 1e-3 && y.abs() < 1e-3);
        let contours = flatten_vector_commands(&commands, 0.05, &budgets).unwrap();
        let points = &contours[0];
        for p in points {
            let r = ((p[0] - 10.0).powi(2) + p[1].powi(2)).sqrt();
            assert!((r - 10.0).abs() < 0.1, "{p:?} is {r} from the centre");
        }
        // A half circle reaches the radius away from its chord.
        assert!(points.iter().any(|p| (p[1].abs() - 10.0).abs() < 0.1));
    }
    // A radius too small to reach is scaled up to a half ellipse.
    let small = parse("M0 0 A1 1 0 0 1 20 0");
    assert!(small.len() > 1);
}

#[test]
fn svg_path_data_beyond_its_budgets_or_finite_range_is_refused() {
    let tight = AssetDecodeBudgets {
        max_svg_commands: 3,
        max_svg_bytes: 64,
        ..AssetDecodeBudgets::default()
    };
    assert!(parse_svg_path_data("M0 0 L1 1 L2 2", &tight).is_ok());
    assert!(parse_svg_path_data("M0 0 L1 1 L2 2 L3 3", &tight).is_err());
    // Implicit repeats count too.
    assert!(parse_svg_path_data("M0 0 1 1 2 2 3 3", &tight).is_err());
    assert!(parse_svg_path_data(&"M0 0 ".repeat(20), &tight).is_err());
    let budgets = AssetDecodeBudgets::default();
    assert!(parse_svg_path_data("M0 0 L1e39 0", &budgets).is_err());
    assert!(parse_svg_path_data("M 1", &budgets).is_err());
    assert!(parse_svg_path_data("hello", &budgets).is_err());
}

#[test]
fn flattening_holds_its_tolerance_and_point_budget() {
    let budgets = AssetDecodeBudgets::default();
    let commands = parse("M0 0 C0 50 100 50 100 0 Z");
    let coarse = flatten_vector_commands(&commands, 5.0, &budgets).unwrap();
    let fine = flatten_vector_commands(&commands, 0.05, &budgets).unwrap();
    let finer = flatten_vector_commands(&commands, 0.0001, &budgets).unwrap();
    assert!(fine[0].len() > coarse[0].len());
    // Tolerances below the minimum are raised to it.
    assert_eq!(fine, finer);
    assert!(flatten_vector_commands(&commands, f32::NAN, &budgets).is_err());
    let tight = AssetDecodeBudgets {
        max_svg_points: 8,
        ..budgets
    };
    assert!(flatten_vector_commands(&commands, 0.05, &tight).is_err());
    // Subpaths with fewer than three distinct points are dropped.
    assert!(
        flatten_vector_commands(&[mv(0.0, 0.0), ln(5.0, 0.0)], 0.25, &budgets)
            .unwrap()
            .is_empty()
    );
}

fn assert_triangles_positive(shape: &Triangulation2D) {
    for t in &shape.triangles {
        let [a, b, c] = t.map(|i| shape.points[i as usize]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert!(area >= 0.0, "triangle {t:?} is clockwise");
    }
}

#[test]
fn a_concave_l_shape_triangulates_into_four_triangles_of_its_area() {
    let l_shape = vec![
        [0.0, 0.0],
        [20.0, 0.0],
        [20.0, 10.0],
        [10.0, 10.0],
        [10.0, 20.0],
        [0.0, 20.0],
    ];
    for contour in [l_shape.clone(), l_shape.iter().rev().copied().collect()] {
        let shape = triangulate_polygon_2d(&[contour]).unwrap();
        assert_eq!(shape.triangles.len(), 4);
        assert!((shape.area() - 300.0).abs() < 1e-9);
        assert_triangles_positive(&shape);
    }
}

#[test]
fn a_five_pointed_star_triangulates_into_eight_triangles_of_its_area() {
    let star: Vec<[f32; 2]> = (0..10)
        .map(|i| {
            let angle = std::f32::consts::PI * i as f32 / 5.0;
            let r = if i % 2 == 0 { 50.0 } else { 20.0 };
            [r * angle.cos(), r * angle.sin()]
        })
        .collect();
    let shape = triangulate_polygon_2d(std::slice::from_ref(&star)).unwrap();
    assert_eq!(shape.triangles.len(), 8);
    let expected = triangulate::signed_area(&star).abs();
    assert!(expected > 0.0);
    assert!((shape.area() - expected).abs() < 1e-3);
    assert_triangles_positive(&shape);
}

#[test]
fn holes_are_bridged_in_and_separate_shapes_are_kept() {
    let square = |x0: f32, y0: f32, x1: f32, y1: f32| vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    let ring =
        triangulate_polygon_2d(&[square(0.0, 0.0, 30.0, 30.0), square(10.0, 10.0, 20.0, 20.0)])
            .unwrap();
    // Eight points plus the two bridge revisits, less two.
    assert_eq!(ring.triangles.len(), 8);
    assert!((ring.area() - 800.0).abs() < 1e-9);
    assert_triangles_positive(&ring);
    // The hole is wound clockwise, the outline counter-clockwise.
    assert!(triangulate::signed_area(&ring.points[ring.contours[0].clone()]) > 0.0);
    assert!(triangulate::signed_area(&ring.points[ring.contours[1].clone()]) < 0.0);

    let two =
        triangulate_polygon_2d(&[square(0.0, 0.0, 10.0, 10.0), square(20.0, 0.0, 25.0, 10.0)])
            .unwrap();
    assert_eq!(two.triangles.len(), 4);
    assert!((two.area() - 150.0).abs() < 1e-9);

    assert!(triangulate_polygon_2d(&[]).is_err());
    assert!(triangulate_polygon_2d(&[vec![[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]]]).is_err());
}

fn check_mesh(mesh: &TriangulatedMesh) {
    validate_mesh_buffers(
        &mesh.vertices,
        &mesh.indices,
        &AssetDecodeBudgets::default(),
    )
    .unwrap();
    for v in &mesh.vertices {
        let n = v.normal;
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!(
            (length - 1.0).abs() < 1e-5,
            "normal {n:?} is not unit length"
        );
        assert!(
            v.uv.iter().all(|c| (0.0..=1.0).contains(c)),
            "uv {:?}",
            v.uv
        );
        for axis in 0..3 {
            assert!(v.pos[axis] >= mesh.bounds_min[axis] && v.pos[axis] <= mesh.bounds_max[axis]);
        }
    }
    for t in mesh.indices.chunks(3) {
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| mesh.vertices[i as usize]);
        let e1 = [
            b.pos[0] - a.pos[0],
            b.pos[1] - a.pos[1],
            b.pos[2] - a.pos[2],
        ];
        let e2 = [
            c.pos[0] - a.pos[0],
            c.pos[1] - a.pos[1],
            c.pos[2] - a.pos[2],
        ];
        let face = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        let length = (face[0] * face[0] + face[1] * face[1] + face[2] * face[2]).sqrt();
        if length > 1e-6 {
            let dot =
                (face[0] * a.normal[0] + face[1] * a.normal[1] + face[2] * a.normal[2]) / length;
            assert!(
                dot > 0.99,
                "triangle {t:?} faces away from its normal ({dot})"
            );
        }
    }
}

#[test]
fn an_extruded_square_has_caps_and_outward_walls() {
    let budgets = AssetDecodeBudgets::default();
    let options = ExtrudeOptions {
        depth: 4.0,
        ..ExtrudeOptions::default()
    };
    let mesh = extrude_vector_to_mesh3d(&rect(0.0, 0.0, 10.0, 10.0), options, &budgets).unwrap();
    assert_eq!(mesh.vertices.len(), 4 + 4 + 16);
    assert_eq!(mesh.indices.len(), 6 + 6 + 24);
    assert_eq!(mesh.bounds_min, [0.0, 0.0, -2.0]);
    assert_eq!(mesh.bounds_max, [10.0, 10.0, 2.0]);
    check_mesh(&mesh);
    let front: Vec<&Vertex3D> = mesh
        .vertices
        .iter()
        .filter(|v| v.normal == [0.0, 0.0, 1.0])
        .collect();
    let back: Vec<&Vertex3D> = mesh
        .vertices
        .iter()
        .filter(|v| v.normal == [0.0, 0.0, -1.0])
        .collect();
    assert_eq!((front.len(), back.len()), (4, 4));
    assert!(front.iter().all(|v| v.pos[2] == 2.0));
    assert!(back.iter().all(|v| v.pos[2] == -2.0));
    for v in mesh.vertices.iter().filter(|v| v.normal[2] == 0.0) {
        let outward = (v.pos[0] - 5.0) * v.normal[0] + (v.pos[1] - 5.0) * v.normal[1];
        assert!(outward > 0.0, "wall normal {:?} at {:?}", v.normal, v.pos);
    }

    let flat = extrude_vector_to_mesh3d(
        &rect(0.0, 0.0, 10.0, 10.0),
        ExtrudeOptions {
            depth: 0.0,
            back_cap: false,
            ..ExtrudeOptions::default()
        },
        &budgets,
    )
    .unwrap();
    assert_eq!((flat.vertices.len(), flat.indices.len()), (4, 6));
    check_mesh(&flat);
}

#[test]
fn hole_walls_face_into_the_hole_and_curved_concave_paths_extrude_cleanly() {
    let budgets = AssetDecodeBudgets::default();
    let mut commands = rect(0.0, 0.0, 30.0, 30.0);
    commands.extend(rect(10.0, 10.0, 20.0, 20.0));
    let mesh = extrude_vector_to_mesh3d(&commands, ExtrudeOptions::default(), &budgets).unwrap();
    check_mesh(&mesh);
    for v in mesh.vertices.iter().filter(|v| v.normal[2] == 0.0) {
        let (x, y) = (v.pos[0], v.pos[1]);
        let on_hole = (10.0..=20.0).contains(&x) && (10.0..=20.0).contains(&y);
        let outward = (x - 15.0) * v.normal[0] + (y - 15.0) * v.normal[1];
        assert_eq!(
            outward < 0.0,
            on_hole,
            "wall normal {:?} at {:?}",
            v.normal,
            v.pos
        );
    }

    let heart =
        parse("M50 30 C50 0 0 0 0 30 C0 60 50 80 50 100 C50 80 100 60 100 30 C100 0 50 0 50 30 Z");
    let mesh = extrude_vector_to_mesh3d(&heart, ExtrudeOptions::default(), &budgets).unwrap();
    check_mesh(&mesh);
}

#[test]
fn a_bevel_draws_the_front_cap_in_and_slants_its_normals() {
    let budgets = AssetDecodeBudgets::default();
    let options = ExtrudeOptions {
        depth: 6.0,
        bevel: Some(BevelOptions {
            inset: 1.0,
            depth: 1.0,
        }),
        ..ExtrudeOptions::default()
    };
    let mesh = extrude_vector_to_mesh3d(&rect(0.0, 0.0, 10.0, 10.0), options, &budgets).unwrap();
    assert_eq!(mesh.vertices.len(), 4 + 4 + 16 + 16);
    check_mesh(&mesh);
    let front: Vec<[f32; 3]> = mesh
        .vertices
        .iter()
        .filter(|v| v.normal == [0.0, 0.0, 1.0])
        .map(|v| v.pos)
        .collect();
    assert!(front
        .iter()
        .all(|p| (1.0..=9.0).contains(&p[0]) && (1.0..=9.0).contains(&p[1])));
    let slanted = mesh
        .vertices
        .iter()
        .filter(|v| v.normal[2] > 0.0 && v.normal[2] < 1.0)
        .count();
    assert_eq!(slanted, 16);
}

#[test]
fn extrusion_refuses_meshes_beyond_the_vertex_or_index_budget() {
    let commands = rect(0.0, 0.0, 10.0, 10.0);
    let few_vertices = AssetDecodeBudgets {
        max_mesh_vertices: 23,
        ..AssetDecodeBudgets::default()
    };
    let few_indices = AssetDecodeBudgets {
        max_mesh_indices: 35,
        ..AssetDecodeBudgets::default()
    };
    let options = ExtrudeOptions::default();
    assert!(extrude_vector_to_mesh3d(&commands, options, &few_vertices).is_err());
    assert!(extrude_vector_to_mesh3d(&commands, options, &few_indices).is_err());
    let exact = AssetDecodeBudgets {
        max_mesh_vertices: 24,
        max_mesh_indices: 36,
        ..AssetDecodeBudgets::default()
    };
    assert!(extrude_vector_to_mesh3d(&commands, options, &exact).is_ok());
    let bad = ExtrudeOptions {
        depth: f32::NAN,
        ..options
    };
    assert!(extrude_vector_to_mesh3d(&commands, bad, &exact).is_err());
}

#[test]
fn mesh_buffers_with_bad_indices_or_values_are_refused() {
    let budgets = AssetDecodeBudgets::default();
    let vertex = Vertex3D {
        pos: [0.0; 3],
        normal: [0.0, 0.0, 1.0],
        uv: [0.0; 2],
    };
    let vertices = vec![vertex; 3];
    assert!(validate_mesh_buffers(&vertices, &[0, 1, 2], &budgets).is_ok());
    assert!(validate_mesh_buffers(&vertices, &[0, 1, 3], &budgets).is_err());
    assert!(validate_mesh_buffers(&vertices, &[0, 1], &budgets).is_err());
    let mut broken = vertices.clone();
    broken[1].uv[0] = f32::NAN;
    assert!(validate_mesh_buffers(&broken, &[0, 1, 2], &budgets).is_err());
    let tight = AssetDecodeBudgets {
        max_mesh_vertices: 2,
        ..budgets
    };
    assert!(validate_mesh_buffers(&vertices, &[0, 1, 2], &tight).is_err());
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

fn jpeg_header(sof: u8, width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8];
    // An APP0 segment the parser has to skip.
    bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
    bytes.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    bytes.extend_from_slice(&[0xFF, sof, 0x00, 0x11, 8]);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes
}

fn riff_webp(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&((4 + 8 + body.len()) as u32).to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(chunk);
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

#[test]
fn a_png_announcing_65535_square_pixels_is_refused_from_its_header() {
    let budgets = AssetDecodeBudgets::default();
    let bomb = png_header(65_535, 65_535);
    assert_eq!(bomb.len(), 33);
    let error = validate_image_header(&bomb, &budgets).unwrap_err();
    assert!(error.to_string().contains("65535x65535"), "{error}");

    let info = validate_image_header(&png_header(64, 32), &budgets).unwrap();
    assert_eq!(
        info,
        ImageHeaderInfo {
            format: ImageFormat::Png,
            width: 64,
            height: 32,
            decoded_rgba_bytes: 64 * 32 * 4,
        }
    );
    // Within each dimension but over the pixel budget.
    let tall = AssetDecodeBudgets {
        max_image_pixels: 1000,
        ..budgets
    };
    assert!(validate_image_header(&png_header(64, 32), &tall).is_err());
    assert!(validate_image_header(&png_header(0, 32), &budgets).is_err());
    assert!(validate_image_header(&png_header(64, 32)[..20], &budgets).is_err());
}

#[test]
fn jpeg_frames_are_read_past_other_segments_and_a_progressive_bomb_is_refused() {
    let budgets = AssetDecodeBudgets::default();
    let bomb = jpeg_header(0xC2, 60_000, 60_000);
    assert!(validate_image_header(&bomb, &budgets).is_err());
    for sof in [0xC0, 0xC1, 0xC2] {
        let info = validate_image_header(&jpeg_header(sof, 100, 50), &budgets).unwrap();
        assert_eq!(
            (info.format, info.width, info.height),
            (ImageFormat::Jpeg, 100, 50)
        );
    }
    assert!(validate_image_header(&jpeg_header(0xC3, 100, 50), &budgets).is_err());
    assert!(validate_image_header(&jpeg_header(0xC0, 100, 0), &budgets).is_err());
    assert!(validate_image_header(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2], &budgets).is_err());
    assert!(validate_image_header(&[0xFF, 0xD8, 0xFF], &budgets).is_err());
}

#[test]
fn webp_headers_of_every_kind_are_read_and_an_extended_bomb_is_refused() {
    let budgets = AssetDecodeBudgets::default();
    let mut vp8x = vec![0u8; 10];
    vp8x[4..7].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    vp8x[7..10].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    assert!(validate_image_header(&riff_webp(b"VP8X", &vp8x), &budgets).is_err());
    vp8x[4..7].copy_from_slice(&99u32.to_le_bytes()[..3]);
    vp8x[7..10].copy_from_slice(&49u32.to_le_bytes()[..3]);
    let info = validate_image_header(&riff_webp(b"VP8X", &vp8x), &budgets).unwrap();
    assert_eq!(
        (info.format, info.width, info.height),
        (ImageFormat::WebP, 100, 50)
    );

    let bits: u32 = 9 | (19 << 14);
    let mut vp8l = vec![0x2F];
    vp8l.extend_from_slice(&bits.to_le_bytes());
    vp8l.extend_from_slice(&[0; 5]);
    let info = validate_image_header(&riff_webp(b"VP8L", &vp8l), &budgets).unwrap();
    assert_eq!((info.width, info.height), (10, 20));

    let mut vp8 = vec![0, 0, 0, 0x9D, 0x01, 0x2A];
    vp8.extend_from_slice(&30u16.to_le_bytes());
    vp8.extend_from_slice(&40u16.to_le_bytes());
    let info = validate_image_header(&riff_webp(b"VP8 ", &vp8), &budgets).unwrap();
    assert_eq!((info.width, info.height), (30, 40));
}

#[test]
fn qoi_and_bmp_headers_are_read_and_unknown_or_oversized_images_are_refused() {
    let budgets = AssetDecodeBudgets::default();
    let mut qoi = b"qoif".to_vec();
    qoi.extend_from_slice(&7u32.to_be_bytes());
    qoi.extend_from_slice(&9u32.to_be_bytes());
    qoi.extend_from_slice(&[4, 0]);
    let info = validate_image_header(&qoi, &budgets).unwrap();
    assert_eq!(
        (info.format, info.width, info.height),
        (ImageFormat::Qoi, 7, 9)
    );

    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&[0; 12]);
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&16i32.to_le_bytes());
    bmp.extend_from_slice(&(-8i32).to_le_bytes());
    let info = validate_image_header(&bmp, &budgets).unwrap();
    assert_eq!(
        (info.format, info.width, info.height),
        (ImageFormat::Bmp, 16, 8)
    );

    assert!(validate_image_header(b"GIF89a\0\0\0\0", &budgets).is_err());
    let small = AssetDecodeBudgets {
        max_image_file_bytes: 16,
        ..budgets
    };
    assert!(validate_image_header(&png_header(4, 4), &small).is_err());
}

fn nested_svg(depth: usize) -> String {
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
    for _ in 1..depth {
        svg.push_str("<g>");
    }
    svg.push_str(r#"<path d="M0 0 L10 0 L10 10 Z"/>"#);
    for _ in 1..depth {
        svg.push_str("</g>");
    }
    svg.push_str("</svg>");
    svg
}

#[test]
fn svg_documents_are_summarised_and_nesting_beyond_32_levels_is_refused() {
    let budgets = AssetDecodeBudgets::default();
    // The path itself is one level below the deepest group.
    let summary = validate_svg_document(nested_svg(31).as_bytes(), &budgets).unwrap();
    assert_eq!(summary.max_depth, 32);
    assert_eq!(summary.element_count, 32);
    assert_eq!(summary.path_count, 1);
    assert_eq!(summary.path_commands, 4);
    assert!(validate_svg_document(nested_svg(32).as_bytes(), &budgets).is_err());

    let doc = br##"<?xml version="1.0"?><!-- a comment --><svg viewBox="0 0 10 10"><title>Leaf &amp; stem</title><path d="M0 0 h10 v10 z" fill="red"/><use href="#a"/></svg>"##;
    let summary = validate_svg_document(doc, &budgets).unwrap();
    assert_eq!(summary.element_count, 4);
    assert_eq!(summary.path_count, 1);
}

#[test]
fn svg_entities_scripts_handlers_and_outside_references_are_refused() {
    let budgets = AssetDecodeBudgets::default();
    let refused = [
        r#"<!DOCTYPE svg [<!ENTITY a "aaaaaaaa">]><svg>&a;</svg>"#,
        r#"<svg><!ENTITY a "a"></svg>"#,
        r#"<svg><script>alert(1)</script></svg>"#,
        r#"<svg><SCRIPT>alert(1)</SCRIPT></svg>"#,
        r#"<svg><a href="javascript:alert(1)"/></svg>"#,
        r#"<svg><image href="http://example.com/x.png"/></svg>"#,
        r#"<svg><image xlink:href="https://example.com/x.png"/></svg>"#,
        r#"<svg><image href="//example.com/x.png"/></svg>"#,
        r#"<svg><image href="file:///etc/passwd"/></svg>"#,
        r#"<svg onload="alert(1)"></svg>"#,
        r#"<svg><g></svg>"#,
        r#"<svg></g>"#,
        r#"<svg><path d="M0 0 L"/></svg>"#,
        r#"<svg><path d=M0/></svg>"#,
        "",
    ];
    for doc in refused {
        assert!(
            validate_svg_document(doc.as_bytes(), &budgets).is_err(),
            "{doc}"
        );
    }
    assert!(validate_svg_document(b"<svg>\xFF</svg>", &budgets).is_err());
    let few = AssetDecodeBudgets {
        max_svg_commands: 2,
        ..budgets
    };
    assert!(validate_svg_document(br#"<svg><path d="M0 0 L1 1 L2 2"/></svg>"#, &few).is_err());
    let short = AssetDecodeBudgets {
        max_svg_bytes: 8,
        ..budgets
    };
    assert!(validate_svg_document(b"<svg></svg>", &short).is_err());
}

fn wav(sample_rate: u32, channels: u16, bits: u16, data_bytes: u32) -> Vec<u8> {
    let block_align = channels * bits / 8;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    // An unrelated chunk of odd length, padded, before the format.
    bytes.extend_from_slice(b"LIST");
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&[1, 2, 3, 0]);
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    // A byte rate that understates the real one cannot shorten the clip.
    bytes.extend_from_slice(&(sample_rate * 1000).to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    bytes
}

#[test]
fn a_wav_longer_than_fifteen_seconds_is_refused_from_its_header() {
    let budgets = AssetDecodeBudgets::default();
    let info = validate_audio_header(&wav(8_000, 2, 16, 8_000 * 4 * 10), &budgets).unwrap();
    assert_eq!(
        info,
        AudioHeaderInfo {
            format: AudioFormat::Wav,
            channels: 2,
            sample_rate: 8_000,
            duration_ms: 10_000,
        }
    );
    let error = validate_audio_header(&wav(8_000, 2, 16, 8_000 * 4 * 16), &budgets).unwrap_err();
    assert!(error.to_string().contains("lasts 16 seconds"), "{error}");
    assert!(validate_audio_header(&wav(0, 2, 16, 100), &budgets).is_err());
    assert!(validate_audio_header(&wav(8_000, 2, 16, 100)[..40], &budgets).is_err());
}

fn ogg_page(granule: u64, packet: &[u8]) -> Vec<u8> {
    let mut page = b"OggS\0\x02".to_vec();
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&[0; 12]);
    page.push(1);
    page.push(packet.len() as u8);
    page.extend_from_slice(packet);
    page
}

#[test]
fn ogg_and_flac_durations_come_from_their_headers_and_are_capped() {
    let budgets = AssetDecodeBudgets::default();
    let mut vorbis = b"\x01vorbis".to_vec();
    vorbis.extend_from_slice(&0u32.to_le_bytes());
    vorbis.push(2);
    vorbis.extend_from_slice(&44_100u32.to_le_bytes());
    vorbis.extend_from_slice(&[0; 14]);
    let clip = |samples: u64| {
        let mut bytes = ogg_page(0, &vorbis);
        bytes.extend_from_slice(&[0x55; 300]);
        bytes.extend(ogg_page(samples, &[]));
        bytes
    };
    let info = validate_audio_header(&clip(44_100 * 3), &budgets).unwrap();
    assert_eq!(
        (
            info.format,
            info.channels,
            info.sample_rate,
            info.duration_ms
        ),
        (AudioFormat::OggVorbis, 2, 44_100, 3_000)
    );
    assert!(validate_audio_header(&clip(44_100 * 20), &budgets).is_err());

    let mut opus = b"OpusHead\x01\x01".to_vec();
    opus.extend_from_slice(&312u16.to_le_bytes());
    opus.extend_from_slice(&48_000u32.to_le_bytes());
    opus.extend_from_slice(&[0; 3]);
    let mut bytes = ogg_page(0, &opus);
    bytes.extend(ogg_page(48_000 * 2 + 312, &[]));
    let info = validate_audio_header(&bytes, &budgets).unwrap();
    assert_eq!(
        (info.format, info.duration_ms),
        (AudioFormat::OggOpus, 2_000)
    );

    let flac = |samples: u64| {
        let mut bytes = b"fLaC\x80\x00\x00\x22".to_vec();
        let mut info = [0u8; 34];
        let rate = 44_100u32;
        info[10] = (rate >> 12) as u8;
        info[11] = (rate >> 4) as u8;
        info[12] = ((rate & 0x0F) << 4) as u8 | (1 << 1);
        info[13] = 0xF0 | ((samples >> 32) as u8 & 0x0F);
        info[14..18].copy_from_slice(&(samples as u32).to_be_bytes());
        bytes.extend_from_slice(&info);
        bytes
    };
    let info = validate_audio_header(&flac(44_100 * 5), &budgets).unwrap();
    assert_eq!(
        (
            info.format,
            info.channels,
            info.sample_rate,
            info.duration_ms
        ),
        (AudioFormat::Flac, 2, 44_100, 5_000)
    );
    assert!(validate_audio_header(&flac(44_100 * 20), &budgets).is_err());
    assert!(validate_audio_header(&flac(0), &budgets).is_err());
    assert!(validate_audio_header(b"ID3\x04\0\0\0\0\0\0\0\0", &budgets).is_err());
    let small = AssetDecodeBudgets {
        max_audio_bytes: 16,
        ..budgets
    };
    assert!(validate_audio_header(&flac(44_100), &small).is_err());
}

#[test]
fn fonts_and_wasm_modules_need_their_magic_and_must_fit_their_byte_caps() {
    let budgets = AssetDecodeBudgets {
        max_font_bytes: 64,
        max_wasm_bytes: 64,
        ..AssetDecodeBudgets::default()
    };
    for magic in [
        &[0u8, 1, 0, 0][..],
        b"OTTO",
        b"true",
        b"ttcf",
        b"wOFF",
        b"wOF2",
    ] {
        let mut font = magic.to_vec();
        font.resize(32, 0);
        assert!(validate_font_header(&font, &budgets).is_ok());
        font.resize(65, 0);
        assert!(validate_font_header(&font, &budgets).is_err());
    }
    assert!(validate_font_header(b"GIF89a\0\0\0\0\0\0", &budgets).is_err());
    assert!(validate_font_header(b"OTTO", &budgets).is_err());

    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    assert!(validate_wasm_header(&wasm, &budgets).is_ok());
    wasm.resize(65, 0);
    assert!(validate_wasm_header(&wasm, &budgets).is_err());
    assert!(validate_wasm_header(b"\0asm\x02\0\0\0", &budgets).is_err());
    assert!(validate_wasm_header(b"\0as", &budgets).is_err());
}

#[test]
fn a_bundle_tracker_refuses_the_image_that_exhausts_its_texture_memory() {
    let mut tracker = BundleBudgetTracker::new(AssetDecodeBudgets::default());
    // A 4096x4096 image decodes to the whole 64 MiB texture budget.
    let full = png_header(4096, 4096);
    let info = tracker.add_image(&full).unwrap();
    assert_eq!(info.decoded_rgba_bytes, 64 * 1024 * 1024);
    assert_eq!(tracker.texture_ram_bytes(), 64 * 1024 * 1024);
    let error = tracker.add_image(&png_header(1, 1)).unwrap_err();
    assert!(error.to_string().contains("texture memory"), "{error}");
    // A refused asset leaves the totals as they were.
    assert_eq!(tracker.asset_count(), 1);
    assert_eq!(tracker.total_bytes(), full.len() as u64);
    assert_eq!(tracker.texture_ram_bytes(), 64 * 1024 * 1024);
    // Assets without textures still fit.
    tracker.add_asset(1000, 0).unwrap();
    assert_eq!(tracker.asset_count(), 2);

    let mut counted = BundleBudgetTracker::new(AssetDecodeBudgets {
        max_bundle_asset_count: 2,
        max_bundle_total_bytes: 100,
        ..AssetDecodeBudgets::default()
    });
    counted.add_asset(40, 0).unwrap();
    assert!(counted.add_asset(61, 0).is_err());
    counted.add_asset(60, 0).unwrap();
    assert!(counted.add_asset(0, 0).is_err());
    assert!(counted.add_asset(u64::MAX, u64::MAX).is_err());
}

#[test]
fn strict_untrusted_budgets_are_no_looser_than_the_defaults() {
    let (d, s) = (
        AssetDecodeBudgets::default(),
        AssetDecodeBudgets::strict_untrusted(),
    );
    assert!(s.max_image_file_bytes <= d.max_image_file_bytes);
    assert!(s.max_image_dimension <= d.max_image_dimension);
    assert!(s.max_image_pixels <= d.max_image_pixels);
    assert!(s.max_bundle_texture_ram_bytes <= d.max_bundle_texture_ram_bytes);
    assert!(s.max_svg_bytes <= d.max_svg_bytes);
    assert!(s.max_svg_depth <= d.max_svg_depth);
    assert!(s.max_svg_commands <= d.max_svg_commands);
    assert!(s.max_svg_points <= d.max_svg_points);
    assert!(s.max_mesh_file_bytes <= d.max_mesh_file_bytes);
    assert!(s.max_mesh_vertices <= d.max_mesh_vertices);
    assert!(s.max_mesh_indices <= d.max_mesh_indices);
    assert!(s.max_font_bytes <= d.max_font_bytes);
    assert!(s.max_audio_bytes <= d.max_audio_bytes);
    assert!(s.max_audio_duration_ms <= d.max_audio_duration_ms);
    assert!(s.max_text_bytes <= d.max_text_bytes);
    assert!(s.max_bundle_text_bytes <= d.max_bundle_text_bytes);
    assert!(s.max_wasm_bytes <= d.max_wasm_bytes);
    assert!(s.max_bundle_total_bytes <= d.max_bundle_total_bytes);
    assert!(s.max_bundle_asset_count <= d.max_bundle_asset_count);
    assert_eq!(d.max_image_file_bytes, 16 * 1024 * 1024);
    assert_eq!(d.max_svg_depth, 32);
    assert_eq!(d.max_mesh_indices, 196_608);
    assert_eq!(d.max_audio_duration_ms, 15_000);
    assert_eq!(d.max_bundle_asset_count, 256);
    // The largest image alone fills a bundle's texture budget.
    assert_eq!(d.max_image_pixels * 4, d.max_bundle_texture_ram_bytes);
}

fn svg_pixel(picture: &RasterizedSvgDocument, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * picture.width + x) * 4) as usize;
    picture.rgba[at..at + 4].try_into().unwrap()
}

#[test]
fn every_shipped_svg_emblem_rasterises_to_a_crisp_bounded_picture() {
    use crate::theme_bundle::{shipped_bundle_source, BundleAssetSource};
    use seeddesk_appearance::appearance::theme::{BundleAssetKind, Theme, SHIPPED};
    let budgets = AssetDecodeBudgets::strict_untrusted();
    // (asset, a user-space point inside the shape, one in a hole, its fill)
    let expected = [
        ("paper-seal", (50, 10), (50, 20), [0x2b, 0x21, 0x18]),
        ("scifi-reticle", (50, 8), (30, 30), [0x7f, 0xe8, 0xff]),
        ("pit-arch", (20, 80), (50, 60), [0xb4, 0x53, 0x2a]),
    ];
    for (id, inside, hole, rgb) in expected {
        let bytes = SHIPPED
            .iter()
            .find_map(|shipped| {
                let theme = Theme::parse(shipped.file).ok()?;
                let asset = theme
                    .bundle?
                    .assets
                    .into_iter()
                    .find(|a| a.id == id && a.kind == BundleAssetKind::Svg)?;
                let source = shipped_bundle_source(shipped.name)?;
                source.read_asset(&asset.path, asset.max_bytes).ok()
            })
            .unwrap_or_else(|| panic!("shipped SVG asset {id}"));
        let picture = rasterize_svg_document(&bytes, &budgets)
            .unwrap()
            .unwrap_or_else(|| panic!("{id} paints something"));
        // 100 × 100 user units at twice their size.
        assert_eq!((picture.width, picture.height), (200, 200), "{id}");
        assert_eq!(picture.rgba.len(), 200 * 200 * 4);
        let at = |(x, y): (u32, u32)| svg_pixel(&picture, x * 2 + 1, y * 2 + 1);
        assert_eq!(at(inside), [rgb[0], rgb[1], rgb[2], 255], "{id}: inside");
        assert_eq!(at(hole)[3], 0, "{id}: the even-odd hole stays clear");
        assert_eq!(at((0, 0))[3], 0, "{id}: the corner stays clear");
        let painted = picture
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count();
        assert!(painted > 200 * 200 / 10, "{id}: {painted} pixels painted");
        // Straight colour on the anti-aliased edge too, to within what
        // eight bits of coverage can carry.
        assert!(picture
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] >= 64 && p[3] < 255)
            .all(|p| p[..3].iter().zip(rgb).all(|(c, e)| c.abs_diff(e) <= 4)));
    }
}

#[test]
fn svg_documents_rasterise_their_fills_rules_and_viewbox_within_the_budgets() {
    let budgets = AssetDecodeBudgets::default();
    let raster = |svg: &str| rasterize_svg_document(svg.as_bytes(), &budgets).unwrap();

    // Default fill is opaque black, nonzero; the viewBox is fitted to the
    // intrinsic size, here 20 × 10 units at twice their size.
    let picture = raster(
        r#"<svg viewBox="10 10 20 10" width="20" height="10"><path d="M10 10 H20 V20 H10 Z"/></svg>"#,
    )
    .unwrap();
    assert_eq!((picture.width, picture.height), (40, 20));
    assert_eq!(svg_pixel(&picture, 5, 5), [0, 0, 0, 255]);
    assert_eq!(svg_pixel(&picture, 30, 5)[3], 0);

    let picture = raster(
        r##"<svg viewBox="0 0 10 10"><g fill="#f00" fill-opacity="0.5"><path d="M0 0 H5 V10 H0 Z"/></g><path style="fill: #00ff0080" d="M5 0 H10 V10 H5 Z"/></svg>"##,
    )
    .unwrap();
    let near = |p: [u8; 4], e: [u8; 4]| p.iter().zip(e).all(|(c, e)| c.abs_diff(e) <= 2);
    assert!(near(svg_pixel(&picture, 4, 10), [255, 0, 0, 128]));
    assert!(near(svg_pixel(&picture, 15, 10), [0, 255, 0, 128]));

    // Nonzero fills a doubly wound inner square; even-odd leaves it clear.
    let square = "M0 0 H10 V10 H0 Z M3 3 H7 V7 H3 Z";
    let nonzero = raster(&format!(
        r#"<svg viewBox="0 0 10 10"><path d="{square}"/></svg>"#
    ))
    .unwrap();
    let evenodd = raster(&format!(
        r#"<svg viewBox="0 0 10 10"><path fill-rule="evenodd" d="{square}"/></svg>"#
    ))
    .unwrap();
    assert_eq!(svg_pixel(&nonzero, 10, 10)[3], 255);
    assert_eq!(svg_pixel(&evenodd, 10, 10)[3], 0);
    assert_eq!(svg_pixel(&evenodd, 1, 1)[3], 255);

    for svg in [
        r#"<svg viewBox="0 0 10 10"></svg>"#,
        r#"<svg viewBox="0 0 10 10"><path fill="none" d="M0 0 H10 V10 Z"/></svg>"#,
        r#"<svg viewBox="0 0 10 10"><defs><path d="M0 0 H10 V10 Z"/></defs></svg>"#,
        r#"<svg viewBox="0 0 10 10"><g display="none"><path d="M0 0 H10 V10 Z"/></g></svg>"#,
        r#"<svg viewBox="0 0 10 10"><g transform="scale(2)"><path d="M0 0 H10 V10 Z"/></g></svg>"#,
    ] {
        assert!(raster(svg).is_none(), "{svg}");
    }

    // No size at all: 100 × 100 at twice that, held to the 512 pixel side.
    let picture = raster(r#"<svg><path d="M0 0 H100 V100 Z"/></svg>"#).unwrap();
    assert_eq!((picture.width, picture.height), (200, 200));
    let picture =
        raster(r#"<svg viewBox="0 0 1000 500"><path d="M0 0 H1000 V500 Z"/></svg>"#).unwrap();
    assert_eq!(
        (picture.width, picture.height),
        (MAX_SVG_RASTER_DIMENSION, 256)
    );

    // Tight image budgets lower the picture further, keeping its shape.
    let tight = AssetDecodeBudgets {
        max_image_dimension: 64,
        max_image_pixels: 1024,
        ..AssetDecodeBudgets::default()
    };
    let picture = rasterize_svg_document(
        br#"<svg viewBox="0 0 100 50"><path d="M0 0 H100 V50 Z"/></svg>"#,
        &tight,
    )
    .unwrap()
    .unwrap();
    assert!(picture.width <= 64 && u64::from(picture.width * picture.height) <= 1024);
    assert!(picture.width.abs_diff(picture.height * 2) <= 1);

    // What validation refuses is refused here too.
    assert!(rasterize_svg_document(br#"<svg><script>x</script></svg>"#, &budgets).is_err());
}

#[test]
fn an_svg_documents_paths_share_one_command_budget() {
    let budgets = AssetDecodeBudgets {
        max_svg_commands: 4,
        ..AssetDecodeBudgets::default()
    };
    // Each path alone fits; together they do not.
    let one = br#"<svg><path d="M0 0 L1 1 L2 2"/></svg>"#;
    let two = br#"<svg><path d="M0 0 L1 1 L2 2"/><path d="M5 5 L6 6 L7 7"/></svg>"#;
    assert_eq!(
        validate_svg_document(one, &budgets).unwrap().path_commands,
        3
    );
    let error = validate_svg_document(two, &budgets).unwrap_err();
    assert!(
        format!("{error:#}").contains("more than 1 commands"),
        "{error:#}"
    );
    assert!(rasterize_svg_document(two, &budgets).is_err());
}

#[test]
fn implicitly_repeated_path_commands_stop_parsing_at_the_limit() {
    let budgets = AssetDecodeBudgets {
        max_svg_commands: 8,
        ..AssetDecodeBudgets::default()
    };
    // One letter standing for tens of thousands of line commands.
    let repeated = format!("M0 0{}", " 1 1".repeat(50_000));
    let error = parse_svg_path_data(&repeated, &budgets).unwrap_err();
    assert!(
        format!("{error:#}").contains("more than 8 commands"),
        "{error:#}"
    );
    // A path given less than the whole limit stops at what it was given.
    assert!(super::triangulate::parse_svg_path_data_within("M0 0 L1 1 L2 2", &budgets, 2).is_err());
    assert_eq!(
        super::triangulate::parse_svg_path_data_within("M0 0 L1 1", &budgets, 2)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn an_svg_picture_is_admitted_before_it_is_drawn() {
    let doc = br##"<svg width="10" height="5"><path d="M0 0 H10 V5 H0 Z" fill="#ff0000"/></svg>"##;
    let budgets = AssetDecodeBudgets::default();
    let mut asked = Vec::new();
    let error = rasterize_svg_document_admitted(doc, &budgets, &mut |bytes| {
        asked.push(bytes);
        anyhow::bail!("no room for the picture")
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("no room"), "{error:#}");
    // Twice the intrinsic size, four bytes a pixel.
    assert_eq!(asked, vec![20 * 10 * 4]);

    let mut asked = Vec::new();
    let picture = rasterize_svg_document_admitted(doc, &budgets, &mut |bytes| {
        asked.push(bytes);
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert_eq!(asked, vec![picture.rgba.len() as u64]);

    // Nothing to paint: nothing to admit.
    let empty = br#"<svg width="10" height="5"><g/></svg>"#;
    let mut called = false;
    assert!(rasterize_svg_document_admitted(empty, &budgets, &mut |_| {
        called = true;
        Ok(())
    })
    .unwrap()
    .is_none());
    assert!(!called);
}
