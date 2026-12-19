use super::*;

const SIZE: [f32; 2] = [640.0, 480.0];

fn context(toward: Option<[f32; 2]>) -> Context {
    Context {
        size: SIZE,
        toward,
        seed: 42,
    }
}

fn lattice_of(kind: Kind, shown: f32, toward: Option<[f32; 2]>) -> Lattice {
    Deform::of(kind).lattice(shown, &context(toward))
}

fn read(value: serde_json::Value) -> Deform {
    serde_json::from_value(value).expect("a deformer")
}

fn at(lattice: &Lattice, column: u8, row: u8) -> [f32; 2] {
    let index = usize::from(row) * usize::from(lattice.columns) + usize::from(column);
    let offset = lattice.offsets[index];
    [
        f32::from(column) / f32::from(lattice.columns - 1) * SIZE[0] + offset[0],
        f32::from(row) / f32::from(lattice.rows - 1) * SIZE[1] + offset[1],
    ]
}

#[test]
fn every_deformer_stands_flat_once_drawn_and_stays_in_bounds_on_its_way() {
    for kind in Kind::ALL {
        let deform = Deform::of(kind);
        let toward = Some([300.0, 600.0]);
        assert!(
            deform.lattice(1.0, &context(toward)).is_flat(),
            "{} still bends a window as drawn",
            kind.name()
        );
        for step in 0..=20 {
            let shown = step as f32 / 20.0;
            let lattice = deform.lattice(shown, &context(toward));
            assert!((2..=MAX_SIDE).contains(&lattice.columns), "{}", kind.name());
            assert!((2..=MAX_SIDE).contains(&lattice.rows), "{}", kind.name());
            let points = usize::from(lattice.columns) * usize::from(lattice.rows);
            assert_eq!(lattice.offsets.len(), points, "{}", kind.name());
            assert_eq!(lattice.shade.len(), points, "{}", kind.name());
            assert!(
                lattice
                    .offsets
                    .iter()
                    .flatten()
                    .all(|value| value.is_finite() && value.abs() <= 4.0 * SIZE[0]),
                "{} moves a point too far at {shown}",
                kind.name()
            );
            assert!(lattice
                .shade
                .iter()
                .all(|shade| (-1.0..=1.0).contains(shade)));
        }
        assert!(
            !deform.lattice(0.3, &context(toward)).is_flat(),
            "{} bends nothing on its way",
            kind.name()
        );
    }
}

#[test]
fn parameters_default_are_bounded_and_unknown_ones_pass() {
    let fold = read(serde_json::json!({ "name": "fold" }));
    assert_eq!(fold, Deform::of(Kind::Fold));
    assert_eq!(fold.value("folds"), Some(3.0));
    let fold = read(serde_json::json!({ "name": "fold", "parameters": { "folds": 4 } }));
    assert_eq!(fold.value("folds"), Some(4.0));
    for refused in [
        serde_json::json!({ "name": "fold", "parameters": { "folds": 9 } }),
        serde_json::json!({ "name": "fold", "parameters": { "folds": 2.5 } }),
        serde_json::json!({ "name": "genie", "parameters": { "pinch": 0.0 } }),
    ] {
        assert!(serde_json::from_value::<Deform>(refused).is_err());
    }
    let written: BTreeMap<String, f32> = [("sparkle".to_owned(), 1.0)].into();
    assert_eq!(
        Deform::new(Kind::Genie, &written).expect("passed over"),
        Deform::of(Kind::Genie)
    );
    assert_eq!(
        Deform::unknown_parameters(Kind::Genie, &written),
        vec!["sparkle".to_owned()]
    );
}

#[test]
fn a_deformer_this_build_does_not_know_bends_nothing() {
    let unknown = read(serde_json::json!({ "name": "melt", "parameters": { "speed": 2 } }));
    assert_eq!(unknown.kind, Kind::Unknown);
    assert!(!unknown.bends());
    assert!(unknown.lattice(0.0, &context(None)).is_flat());
}

#[test]
fn every_deformer_is_read_back_exactly_as_it_is_written() {
    for kind in Kind::ALL {
        let deform = Deform::of(kind);
        let written = serde_json::to_value(deform).expect("written");
        assert_eq!(read(written), deform);
    }
}

#[test]
fn a_genie_pours_the_side_nearest_its_button_in_first() {
    let genie = Deform::of(Kind::Genie);
    let toward = Some([100.0, 500.0]);
    let target = [SIZE[0] / 2.0 + 100.0, SIZE[1] / 2.0 + 500.0];
    let halfway = genie.lattice(0.5, &context(toward));
    let bottom_left = at(&halfway, 0, halfway.rows - 1);
    let bottom_right = at(&halfway, halfway.columns - 1, halfway.rows - 1);
    let top_left = at(&halfway, 0, 0);
    assert!(bottom_right[0] - bottom_left[0] < SIZE[0] * 0.3);
    assert!(top_left[1] < bottom_left[1] - 100.0);
    assert!(top_left[1] < target[1] - 200.0, "the top hangs back");
    let gone = genie.lattice(0.0, &context(toward));
    for row in 0..gone.rows {
        for column in 0..gone.columns {
            let point = at(&gone, column, row);
            assert!((point[1] - target[1]).abs() < 1.0);
            assert!((point[0] - target[0]).abs() <= SIZE[0] * 0.05);
        }
    }
}

#[test]
fn a_fold_closes_its_panels_onto_one_edge() {
    let nearly = lattice_of(Kind::Fold, 0.05, None);
    assert_eq!(nearly.rows, 4);
    let top = at(&nearly, 1, 0);
    let bottom = at(&nearly, 1, nearly.rows - 1);
    assert!(top[1].abs() < 1.0, "the top edge stays put");
    assert!(
        bottom[1] < SIZE[1] * 0.25,
        "the bottom rose to {}",
        bottom[1]
    );
    assert!(nearly.shade.iter().any(|shade| *shade > 0.2));
}

#[test]
fn a_paper_plane_flies_to_its_button() {
    let toward = Some([-200.0, 400.0]);
    let folded = lattice_of(Kind::PaperPlane, 0.55, toward);
    let nose = at(&folded, 2, 0);
    let tail = [at(&folded, 0, 4), at(&folded, 4, 4)];
    assert!((nose[0] - SIZE[0] / 2.0).abs() < 1.0);
    assert!(tail[1][0] - tail[0][0] < SIZE[0] * 0.75);
    assert!(folded.shade.iter().any(|shade| *shade > 0.2));
    let arrived = lattice_of(Kind::PaperPlane, 0.0, toward);
    let target = [SIZE[0] / 2.0 - 200.0, SIZE[1] / 2.0 + 400.0];
    for row in 0..arrived.rows {
        for column in 0..arrived.columns {
            let point = at(&arrived, column, row);
            assert!((point[0] - target[0]).hypot(point[1] - target[1]) < SIZE[1] * 0.1);
        }
    }
}

#[test]
fn a_crumple_draws_the_window_into_a_creased_ball() {
    let crumple = Deform::of(Kind::Crumple);
    let ball = crumple.lattice(0.0, &context(None));
    let corner = at(&ball, 0, 0);
    assert!(corner[0] > SIZE[0] * 0.25 && corner[1] > SIZE[1] * 0.25);
    assert!(ball.shade.iter().any(|shade| *shade > 0.1));
    assert!(ball.shade.iter().any(|shade| *shade < -0.1));
    let other = crumple.lattice(
        0.0,
        &Context {
            seed: 7,
            ..context(None)
        },
    );
    assert_ne!(ball, other);
    assert_eq!(
        ball,
        crumple.lattice(0.0, &context(None)),
        "the same each time"
    );
}

#[test]
fn a_curl_peels_from_its_corner() {
    let peeling = lattice_of(Kind::Curl, 0.7, None);
    let corner = at(&peeling, peeling.columns - 1, peeling.rows - 1);
    assert!(corner[0] < SIZE[0] - 20.0 && corner[1] < SIZE[1] - 20.0);
    assert_eq!(at(&peeling, 0, 0), [0.0, 0.0]);
}

#[test]
fn a_flip_turns_about_its_middle_and_a_swing_about_its_hinge() {
    let edge_on = lattice_of(Kind::Flip, 0.0, None);
    let left = at(&edge_on, 0, 3);
    let right = at(&edge_on, edge_on.columns - 1, 3);
    assert!((right[0] - left[0]).abs() < 1.0);
    assert!((left[0] - SIZE[0] / 2.0).abs() < 1.0);
    let open = lattice_of(Kind::Swing, 0.0, None);
    let hinge = at(&open, 3, open.rows - 1);
    assert!(
        (hinge[1] - SIZE[1]).abs() < 0.01,
        "the bottom hinge stays put"
    );
    let top = at(&open, 3, 0);
    assert!(top[1] > 1.0, "the top swings away and is seen shorter");
}

#[test]
fn jelly_squashes_onto_its_bottom_and_springs_back() {
    let squashed = lattice_of(Kind::Jelly, 0.0, None);
    assert!((at(&squashed, 2, 4)[1] - SIZE[1]).abs() < 0.01);
    assert!(at(&squashed, 2, 0)[1] > SIZE[1] * 0.2);
    assert!(at(&squashed, 0, 2)[0] < 0.0, "the middle bulges out");
    let stretched =
        (1..20).any(|step| at(&lattice_of(Kind::Jelly, step as f32 / 20.0, None), 2, 0)[1] < -1.0);
    assert!(stretched, "it stretches past its height on its way");
}

#[test]
fn cathedral_arch_lifts_a_pointed_lancet_crown_and_narrows_its_shoulders() {
    let arch = lattice_of(Kind::CathedralArch, 0.0, None);
    let mid_col = arch.columns / 2;
    let apex = at(&arch, mid_col, 0);
    let top_left = at(&arch, 0, 0);
    let top_right = at(&arch, arch.columns - 1, 0);
    let bottom_left = at(&arch, 0, arch.rows - 1);
    let bottom_right = at(&arch, arch.columns - 1, arch.rows - 1);
    assert!(
        apex[1] < -SIZE[1] * 0.1,
        "the lancet apex lifts above the top edge: {apex:?}"
    );
    assert!(
        top_left[1] > apex[1] + SIZE[1] * 0.15 && top_right[1] > apex[1] + SIZE[1] * 0.15,
        "the shoulders slope below the pointed peak"
    );
    assert!(
        (top_right[0] - top_left[0]) < (bottom_right[0] - bottom_left[0]) * 0.85,
        "the upper flanks taper inward relative to the grounded base"
    );
    assert!(
        arch.shade[usize::from(mid_col)] < 0.0,
        "keystone catches light"
    );
    assert!(arch.shade[0] > 0.1, "outer pier is shaded");
}

#[test]
fn rose_vault_draws_corners_into_a_ribbed_quatrefoil_dome() {
    let vault = lattice_of(Kind::RoseVault, 0.0, None);
    let mid_col = vault.columns / 2;
    let mid_row = vault.rows / 2;
    let centre = at(&vault, mid_col, mid_row);
    let corner = at(&vault, 0, 0);
    let top_cusp = at(&vault, mid_col, 0);
    assert!(
        (centre[0] - SIZE[0] * 0.5).abs() < 1.0 && (centre[1] - SIZE[1] * 0.5).abs() < 1.0,
        "rose oculus stays centered: {centre:?}"
    );
    assert!(
        corner[0] > SIZE[0] * 0.12 && corner[1] > SIZE[1] * 0.12,
        "corners pinch strongly inward toward the rose oculus: {corner:?}"
    );
    assert!(
        top_cusp[1] < corner[1] - SIZE[1] * 0.06,
        "cardinal gothic cusp lingers outside the pinched corner: cusp={top_cusp:?} corner={corner:?}"
    );
    let centre_idx = usize::from(mid_row) * usize::from(vault.columns) + usize::from(mid_col);
    assert!(
        vault.shade[centre_idx] < -0.1,
        "central oculus catches light"
    );
    assert!(vault.shade[0] > 0.15, "receding corner groin is shaded");
}

#[test]
fn lancet_funnel_leads_with_a_pointed_gothic_spire_into_its_button() {
    let funnel = Deform::of(Kind::LancetFunnel);
    let toward = Some([100.0, 500.0]);
    let target = [SIZE[0] / 2.0 + 100.0, SIZE[1] / 2.0 + 500.0];
    let halfway = funnel.lattice(0.5, &context(toward));
    let mid_col = halfway.columns / 2;
    let spine = at(&halfway, mid_col, halfway.rows / 2);
    let left_flank = at(&halfway, 0, halfway.rows / 2);
    let right_flank = at(&halfway, halfway.columns - 1, halfway.rows / 2);
    assert!(
        spine[1] > left_flank[1] + 20.0 && spine[1] > right_flank[1] + 20.0,
        "central lancet spire leads ahead of trailing shoulders: spine={spine:?} flanks=({left_flank:?}, {right_flank:?})"
    );
    let mid_idx =
        usize::from(halfway.rows / 2) * usize::from(halfway.columns) + usize::from(mid_col);
    assert!(
        halfway.shade[mid_idx] < 0.0,
        "central spire rib catches light"
    );
    let gone = funnel.lattice(0.0, &context(toward));
    for row in 0..gone.rows {
        for column in 0..gone.columns {
            let point = at(&gone, column, row);
            assert!(
                (point[1] - target[1]).abs() < 2.0,
                "arrives at button y: {point:?}"
            );
            assert!(
                (point[0] - target[0]).abs() <= SIZE[0] * 0.06,
                "pinches into button x: {point:?}"
            );
        }
    }
}
