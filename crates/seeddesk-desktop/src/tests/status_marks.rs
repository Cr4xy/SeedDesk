// Marks are design-grid shapes sampled on device pixels rather than logical rectangles, so
// diagonals do not staircase when scaled.

/// Every mark, so a new one cannot be added without meeting what follows.
fn every_status_mark() -> Vec<StatusMark> {
    let mut marks = vec![
        StatusMark::Bell,
        StatusMark::BellSilenced,
        StatusMark::Wireless,
        StatusMark::WiredNetwork,
        StatusMark::Bluetooth,
        StatusMark::Speaker,
        StatusMark::SpeakerWaves,
        StatusMark::SpeakerMuted,
        StatusMark::Microphone,
        StatusMark::Camera,
        StatusMark::Battery,
        StatusMark::BatteryBolt,
        StatusMark::Display,
        StatusMark::Keyboard,
        StatusMark::Overflow,
        StatusMark::Cross,
        StatusMark::Dot,
    ];
    marks.extend((0..=WIRELESS_ARCS).map(StatusMark::WirelessBands));
    marks
}

/// Sums fractional pixel coverage before dividing because rounding individual pixels on thin
/// diagonals would zero out the mark.
fn covered_pixels(mark: StatusMark, half: i32, scale_percent: u32) -> u32 {
    let coverage: u32 = status_mark_runs(mark, half, scale_percent)
        .iter()
        .map(|run| {
            u32::try_from(run.width * run.height).expect("a run is bounded") * u32::from(run.sample)
        })
        .sum();
    coverage / 255
}

#[test]
fn every_mark_draws_something_at_the_size_the_bar_draws_it() {
    for mark in every_status_mark() {
        assert!(
            covered_pixels(mark, status_mark_half(), 100) > 0,
            "{mark:?} would be invisible on a bar"
        );
    }
}

/// A mark must stay in its own square, because the square is the pitch the
/// whole right-hand end of the bar stands on and a mark reaching out of it
/// would touch the mark beside it.
#[test]
fn every_mark_stays_inside_the_square_it_is_drawn_across() {
    for scale_percent in [100_u32, 150, 200, 300] {
        for half in [8_i32, 10, 14] {
            // Matches icon_runs sampling box (center pixel plus logical half-extent).
            let reach = (((half as f32) + 0.5) * scale_percent as f32 / 100.0).ceil() as i32;
            for mark in every_status_mark() {
                for run in status_mark_runs(mark, half, scale_percent).iter() {
                    assert!(
                        run.x >= -reach
                            && run.y >= -reach
                            && run.x + run.width <= reach + 1
                            && run.y + run.height <= reach + 1,
                        "{mark:?} reaches outside its square at {scale_percent}% and half {half}: \
                         {run:?} against {reach}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_mark_is_resampled_for_the_scale_rather_than_magnified() {
    let half = status_mark_half();
    for mark in every_status_mark() {
        let single = covered_pixels(mark, half, 100);
        let double = covered_pixels(mark, half, 200);
        let expected = single * 4;
        // A shape sampled twice as finely covers four times the area, give or
        // take what its own border rounds to at the coarser of the two.
        assert!(
            double >= expected * 4 / 5 && double <= expected * 5 / 4,
            "{mark:?} covers {double} device pixels at 200% against {single} at 100%"
        );
        assert!(
            status_mark_runs(mark, half, 200).len() > status_mark_runs(mark, half, 100).len(),
            "{mark:?} is drawn from more pieces when it is drawn larger"
        );
    }
}

#[test]
fn a_larger_mark_is_the_same_drawing_written_larger() {
    for mark in every_status_mark() {
        let small = covered_pixels(mark, 8, 100);
        let large = covered_pixels(mark, 16, 100);
        assert!(
            large >= small * 3 && large <= small * 5,
            "{mark:?} covers {large} pixels across sixteen against {small} across eight"
        );
    }
}

#[test]
fn a_mark_is_one_image_or_the_runs_it_is_otherwise_drawn_from() {
    let state = desk_state();
    let grid = OutputGrid::of(&state, 0);
    let half = status_mark_half();
    let center = (200, 200);
    for mark in every_status_mark() {
        let mut solids = Vec::new();
        let mut rasters = Vec::new();
        push_status_mark(
            &mut SceneLayers {
                solids: &mut solids,
                rasters: &mut rasters,
                images: true,
            },
            grid,
            mark,
            center,
            half,
            tray_icon_rgba(),
        );
        assert!(
            solids.is_empty() && rasters.len() == 1,
            "{mark:?} is one image and nothing else where a surface may hold one"
        );

        let mut runs = Vec::new();
        push_status_mark(
            &mut SceneLayers {
                solids: &mut runs,
                rasters: &mut Vec::new(),
                images: false,
            },
            grid,
            mark,
            center,
            half,
            tray_icon_rgba(),
        );
        assert!(
            runs.len() > 1,
            "{mark:?} falls back to the runs the same silhouette is drawn from"
        );

        // Both carry the same drawing: the image's premultiplied pixels are
        // exactly the colours the runs are pushed in.
        let image = &rasters[0].image;
        let painted = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] != 0)
            .count();
        let run_pixels: usize = runs
            .iter()
            .map(|element| {
                usize::try_from(
                    element.rectangle.width / units(1) * (element.rectangle.height / units(1)),
                )
                .expect("a run is bounded")
            })
            .sum();
        assert_eq!(
            painted, run_pixels,
            "{mark:?} paints the same pixels either way"
        );
    }
}

/// Counts contiguous ink stretches on a row; touching runs share a body (merely differing in
/// coverage), while a gap separates bodies.
fn ink_stretches_across(runs: &[CoverageRun], row: i32) -> usize {
    let mut columns: Vec<i32> = runs
        .iter()
        .filter(|run| run.y <= row && row < run.y + run.height)
        .flat_map(|run| run.x..run.x + run.width)
        .collect();
    columns.sort_unstable();
    columns.dedup();
    if columns.is_empty() {
        return 0;
    }
    1 + columns
        .windows(2)
        .filter(|pair| pair[1] - pair[0] > 1)
        .count()
}

/// Guards against stroke/node/spread changes closing the gap between the lower two nodes into a
/// single blob across bar sizes.
#[test]
fn the_wired_network_mark_is_nodes_with_space_between_them() {
    for half in [8_i32, 10, 14] {
        let runs = status_mark_runs(StatusMark::WiredNetwork, half, 100);
        let top = runs
            .iter()
            .map(|run| run.y)
            .min()
            .expect("the mark is drawn");
        let bottom = runs
            .iter()
            .map(|run| run.y + run.height)
            .max()
            .expect("the mark is drawn")
            - 1;
        assert_eq!(
            ink_stretches_across(&runs, top),
            1,
            "the top of the mark across {half} is the one node that hangs there"
        );
        assert_eq!(
            ink_stretches_across(&runs, bottom),
            2,
            "the foot of the mark across {half} is two nodes rather than one body"
        );
    }
}

/// The bar's own tray items and its status buttons stand on one pitch, with
/// the same space around every mark, and the two runs meet without a gap.
#[test]
fn the_bars_marks_stand_on_one_pitch() {
    let status = bar_status(desk_shell());
    let tray = status.tray.expect("a full width bar carries the tray");
    let group = status
        .status
        .expect("a full width bar carries the status group")
        .rectangle();
    assert_eq!(tray.right(), group.x, "the two runs meet without a gap");
    assert_eq!(
        tray_item_rect(BarEdge::Bottom, tray, 0).width,
        tray_item_width(),
        "a tray item is one pitch wide"
    );
    for (button, rectangle) in status_button_rects(BarEdge::Bottom, group, desk_shell().status) {
        // The keyboard and the battery carry a reading in words beside their
        // mark, so they are the two the pitch does not bound.
        if matches!(button, SystemButton::Keyboard | SystemButton::Battery) {
            continue;
        }
        assert_eq!(
            rectangle.width,
            tray_item_width(),
            "{button:?} stands on the same pitch a tray item does"
        );
    }
    // And at the shell's own measure the mark inside a box is the same square
    // a program is given for its icon, so nothing about how large a mark is
    // drawn says which of the two drew it.
    assert_eq!(status_icon_size(), TRAY_INLAY_SIZE);
}
