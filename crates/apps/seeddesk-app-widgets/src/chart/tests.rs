//! The chart laid out, painted and pointed at, as a window would.

use super::readout::{self, Anchor, Readout, ReadoutStyle, Row, Side};
use super::series::{self, Look, Series};
use super::*;
use crate::widget::Hierarchy;

const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;
const INK: u32 = 0xff6f_d3ff;
const OTHER: u32 = 0xffc6_a0ff;
const CAP: u32 = 0xff46_ea7b;

fn text() -> Text {
    Text::new().expect("the compiled-in font parses")
}

fn style() -> ChartStyle {
    ChartStyle {
        title_height: 18,
        gutter: 40,
        footer: 16,
        ..ChartStyle::standard()
    }
}

fn chart() -> Chart {
    Chart::lay_out(
        Rect::new(10, 10, 300, 180),
        Axis::plain(Span::new(0.0, 10.0), "Time axis")
            .ticked(Ticks::Numbers { spacing: 60.0 })
            .labelled(Labels::Outside),
        Axis::plain(Span::new(0.0, 100.0), "Value axis")
            .ticked(Ticks::Numbers { spacing: 30.0 })
            .labelled(Labels::Outside)
            .lined(Line::AtEdge),
        true,
        80,
        &style(),
    )
}

use crate::test_harness::TestFrame;

fn frame(draw: impl FnOnce(&mut Canvas)) -> TestFrame {
    TestFrame::paint(WIDTH, HEIGHT, Some(theme::role_background()), draw).keep()
}

#[test]
fn a_chart_is_cut_into_a_title_a_gutter_a_footer_and_a_plot() {
    let chart = chart();
    let style = style();
    assert_eq!(chart.title.height, style.title_height);
    assert!(
        chart.legend.x >= chart.title.x + 80,
        "the legend is beside the title"
    );
    assert_eq!(
        chart.legend.right(),
        chart.title.right(),
        "and runs to the end of its row"
    );
    assert_eq!(chart.gutter.width, style.gutter);
    assert_eq!(
        chart.gutter.right(),
        chart.plot.x,
        "the gutter is left of the plot"
    );
    assert_eq!(
        chart.footer.y,
        chart.plot.bottom(),
        "the footer is under the plot"
    );
    assert_eq!(chart.footer.x, chart.plot.x);
    assert_eq!(chart.footer.width, chart.plot.width);
    assert!(chart
        .frame
        .inset(1)
        .holds(f64::from(chart.plot.x), f64::from(chart.plot.y)));
    assert_eq!(
        chart.place(0.0, 0.0),
        (f64::from(chart.plot.x), f64::from(chart.plot.bottom())),
        "the low ends meet in the bottom left corner"
    );
    assert_eq!(
        chart.place(10.0, 100.0),
        (f64::from(chart.plot.right()), f64::from(chart.plot.y))
    );
    let middle = chart.value_at(chart.x.place(5.0), chart.y.place(50.0));
    assert!((middle.0 - 5.0).abs() < 1e-9 && (middle.1 - 50.0).abs() < 1e-9);
    assert_eq!(
        chart.part_at(f64::from(chart.plot.x + 5), f64::from(chart.plot.y + 5)),
        Some(Part::Plot)
    );
    assert_eq!(
        chart.part_at(f64::from(chart.gutter.x + 2), f64::from(chart.gutter.y + 2)),
        Some(Part::Gutter)
    );
    assert_eq!(
        chart.part_at(f64::from(chart.footer.x + 2), f64::from(chart.footer.y + 2)),
        Some(Part::Footer)
    );
    assert_eq!(chart.part_at(0.0, 0.0), None);
}

#[test]
fn the_ticks_are_round_values_and_the_grid_stands_on_them() {
    let chart = chart();
    let values: Vec<f64> = chart.y_ticks.iter().map(|tick| tick.value).collect();
    assert_eq!(values.first(), Some(&0.0));
    assert_eq!(values.last(), Some(&100.0));
    let step = values[1] - values[0];
    assert!([10.0, 20.0, 50.0].contains(&step), "a step of {step}");
    let style = style();
    let frame = frame(|canvas| chart.paint(canvas, &text(), Some("Values")));
    for tick in &chart.y_ticks[1..chart.y_ticks.len() - 1] {
        let y = tick.at.round() as i32;
        assert_eq!(
            frame.pixel(chart.plot.centre_x(), y),
            style.grid,
            "a line at {}",
            tick.value
        );
    }
    assert_eq!(
        frame.pixel(chart.plot.x, chart.plot.centre_y() + 3),
        style.axis,
        "the axis up the side"
    );
    assert!(
        frame.inked(chart.gutter, style.face) > 20,
        "the value labels are written"
    );
    assert!(
        frame.inked(chart.footer, style.face) > 20,
        "and the ones along the bottom"
    );
    assert!(frame.inked(chart.title, style.face) > 10, "and the title");
}

#[test]
fn a_grid_of_cells_stands_still_on_the_screen() {
    let plot_style = ChartStyle {
        frame: FrameLook::None,
        ..style()
    };
    let chart = Chart::lay_out(
        Rect::new(0, 0, 120, 100),
        Axis::plain(Span::new(0.0, 120.0), "History").ticked(Ticks::Every(12.0)),
        Axis::plain(Span::new(0.0, 1.0), "Share").ticked(Ticks::Pixels(12)),
        false,
        0,
        &plot_style,
    );
    let rows: Vec<i32> = chart
        .y_ticks
        .iter()
        .map(|tick| tick.at.round() as i32)
        .collect();
    assert_eq!(
        rows[..3],
        [88, 76, 64],
        "every twelve pixels up from the bottom"
    );
    let moved = Chart::lay_out(
        Rect::new(0, 0, 120, 100),
        Axis::plain(Span::new(5.0, 125.0), "History").ticked(Ticks::Every(12.0)),
        Axis::plain(Span::new(0.0, 1.0), "Share"),
        false,
        0,
        &plot_style,
    );
    let at = |chart: &Chart, value: f64| {
        chart
            .x_ticks
            .iter()
            .find(|tick| tick.value == value)
            .map(|tick| tick.at)
            .expect("a tick at that value")
    };
    assert_eq!(
        at(&chart, 24.0) - at(&moved, 24.0),
        5.0,
        "a history five readings on has its lines five pixels further left"
    );
}

#[test]
fn a_plane_is_labelled_along_its_axes_and_they_are_drawn_at_nought() {
    let plane = Chart::lay_out(
        Rect::new(0, 0, 320, 200),
        Axis::plain(Span::new(-4.0, 4.0), "x")
            .ticked(Ticks::Numbers { spacing: 90.0 })
            .labelled(Labels::Along)
            .lined(Line::AtZero),
        Axis::plain(Span::new(-2.5, 2.5), "y")
            .ticked(Ticks::Numbers { spacing: 90.0 })
            .labelled(Labels::Along)
            .lined(Line::AtZero),
        false,
        0,
        &ChartStyle::standard(),
    );
    assert_eq!(
        plane.plot,
        plane.frame.inset(1),
        "nothing outside the plot but its edge"
    );
    let frame = frame(|canvas| plane.paint(canvas, &text(), None));
    let (zero_x, zero_y) = plane.place(0.0, 0.0);
    let axis = ChartStyle::standard().axis;
    assert_eq!(frame.pixel(zero_x.round() as i32, 20), axis);
    assert_eq!(frame.pixel(30, zero_y.round() as i32), axis);
    let below = Rect::new(
        plane.plot.x,
        zero_y.round() as i32 + 2,
        zero_x.round() as i32 - 4,
        14,
    );
    let face = ChartStyle::standard().face;
    let grid = ChartStyle::standard().grid;
    let written = (below.y..below.bottom())
        .flat_map(|y| (below.x..below.right()).map(move |x| (x, y)))
        .filter(|(x, y)| ![face, grid].contains(&frame.pixel(*x, *y)))
        .count();
    assert!(written > 10, "labels under the axis");
}

#[test]
fn high_contrast_keeps_the_plot_grid_from_striking_out_the_hint() {
    use seeddesk_ui::appearance::{self, theme::ThemeName};

    let previous = appearance::current();
    for name in ["original", "kohaku"] {
        let mut snapshot = appearance::Snapshot::default();
        snapshot.preferences.theme = ThemeName::new(name).unwrap();
        snapshot.preferences.high_contrast = true;
        appearance::adopt(snapshot);
        let text = text();
        let style = ChartStyle::bevelled();
        let chart = Chart::lay_out(
            Rect::new(0, 0, WIDTH, HEIGHT),
            Axis::plain(Span::new(0.0, 1.0), "x"),
            Axis::plain(Span::new(0.0, 1.0), "y"),
            false,
            0,
            &style,
        );
        let plot = chart.plot;
        let y = plot.bottom() - 4 - (text.line_height(style.label_size) + 2) / 2;
        let draw = |grid| {
            frame(|canvas| {
                chart.paint_frame(canvas, &text, None);
                if grid {
                    canvas.fill(Rect::new(plot.x, y, plot.width, 1), style.grid);
                }
                chart.paint_hint(canvas, &text, "Drag to move");
            })
        };
        let clear = draw(false);
        let crossed = draw(true);
        assert_ne!(clear.pixel(plot.x + 5, y), crossed.pixel(plot.x + 5, y));
        let right = plot.right() - theme::role_gap();
        for x in right - text.measure("Drag to move", style.label_size)..right {
            assert_eq!(clear.pixel(x, y), crossed.pixel(x, y), "{name} at {x}");
        }
    }
    appearance::adopt(previous);
}

#[test]
fn moments_are_ticked_on_the_clock_and_labelled_with_the_day_first() {
    // `2026-10-04 13:00` to `16:00` UTC.
    let start = 1_791_072_000.0 + 13.0 * 3600.0;
    let chart = Chart::lay_out(
        Rect::new(0, 0, 320, 120),
        Axis::plain(Span::new(start, start + 3.0 * 3600.0), "Time axis")
            .ticked(Ticks::Moments {
                zone: TimeZone::utc(),
                spacing: 90.0,
            })
            .labelled(Labels::Outside),
        Axis::plain(Span::new(0.0, 1.0), "Value axis"),
        false,
        0,
        &style(),
    );
    let labels: Vec<&str> = chart
        .x_ticks
        .iter()
        .map(|tick| tick.label.as_str())
        .collect();
    assert_eq!(labels, ["4 Oct 13:00", "14:00", "15:00", "16:00"]);
}

fn painted_series(chart: &Chart, series: &[Series<'_>]) -> TestFrame {
    frame(|canvas| {
        chart.paint(canvas, &text(), None);
        for one in series {
            chart.paint_series(canvas, one);
        }
    })
}

fn plain(frame: Rect) -> Chart {
    Chart::lay_out(
        frame,
        Axis::plain(Span::new(0.0, 10.0), "Time"),
        Axis::plain(Span::new(0.0, 1.0), "Share"),
        false,
        0,
        &ChartStyle {
            frame: FrameLook::None,
            ..style()
        },
    )
}

#[test]
fn a_line_stops_at_a_gap_rather_than_crossing_it() {
    let chart = plain(Rect::new(0, 0, 200, 100));
    let points = [
        (0.0, 0.5),
        (4.0, 0.5),
        (5.0, f64::NAN),
        (6.0, 0.5),
        (10.0, 0.5),
    ];
    let line = Series::new(
        "level",
        INK,
        Look::Line {
            width: 2.0,
            dots: 2.5,
        },
        &points,
    );
    let frame = painted_series(&chart, &[line]);
    assert_eq!(frame.pixel(40, 50), INK, "the first run");
    assert_eq!(frame.pixel(160, 50), INK, "the second run");
    assert_ne!(frame.pixel(100, 50), INK, "nothing across the gap");
    assert_eq!(line.runs().count(), 2);
    assert_eq!(line.at(4.0), Some(0.5));
    assert_eq!(line.at(5.0), None);
}

#[test]
fn bars_stand_on_the_floor_never_vanish_and_wear_their_cap() {
    let chart = plain(Rect::new(0, 0, 100, 100));
    let points = [
        (0.0, 0.0),
        (1.0, 0.0001),
        (2.0, 0.5),
        (3.0, 1.0),
        (4.0, 7.0),
    ];
    let bars = Series::new(
        "load",
        INK,
        Look::Bars {
            width: 1.0,
            cap: Some((CAP, 1)),
            least: 1,
            mirrored: false,
        },
        &points,
    );
    let frame = painted_series(&chart, &[bars]);
    let column = |value: f64| chart.x.place(value).round() as i32 + 2;
    assert_eq!(
        frame.count(Rect::new(column(0.0), 0, 1, 100), INK)
            + frame.count(Rect::new(column(0.0), 0, 1, 100), CAP),
        0
    );
    assert_eq!(
        frame.pixel(column(1.0), 99),
        CAP,
        "a whisker above the floor is a pixel"
    );
    assert_eq!(frame.count(Rect::new(column(2.0), 0, 1, 100), INK), 49);
    assert_eq!(
        frame.pixel(column(2.0), 50),
        CAP,
        "the cap is the top pixel"
    );
    assert_eq!(
        frame.count(Rect::new(column(4.0), 0, 1, 100), INK),
        99,
        "past the top is the top"
    );
    assert_eq!(series::bar_height(&chart, 0.25, 100, 1), 25);
}

#[test]
fn mirrored_bars_stand_about_the_middle() {
    let chart = plain(Rect::new(0, 0, 100, 100));
    let points = [(5.0, 0.5)];
    let shape = Series::new(
        "sound",
        INK,
        Look::Bars {
            width: 1.0,
            cap: None,
            least: 0,
            mirrored: true,
        },
        &points,
    );
    let frame = painted_series(&chart, &[shape]);
    let x = chart.x.place(5.0).round() as i32 + 2;
    assert_eq!(frame.count(Rect::new(x, 0, 1, 50), INK), 25);
    assert_eq!(frame.count(Rect::new(x, 50, 1, 50), INK), 25);
}

#[test]
fn steps_join_each_column_to_the_next_and_leave_quiet_floors_alone() {
    let chart = plain(Rect::new(0, 0, 10, 100));
    let points = [
        (0.0, 0.0),
        (1.0, 0.0),
        (2.0, 0.0),
        (3.0, 0.5),
        (4.0, 0.2),
        (5.0, f64::NAN),
        (6.0, 0.2),
    ];
    let trace = Series::new(
        "receive",
        INK,
        Look::Steps {
            width: 1.0,
            thickness: 1,
            least: 1,
        },
        &points,
    );
    let frame = painted_series(&chart, &[trace]);
    assert_eq!(
        frame.count(Rect::new(0, 0, 1, 100), INK),
        0,
        "nought beside nought is not drawn"
    );
    assert_eq!(
        frame.count(Rect::new(2, 0, 1, 100), INK),
        50,
        "nought rises to the next column"
    );
    assert_eq!(frame.pixel(2, 99), INK, "a pixel off the floor");
    assert_eq!(
        frame.count(Rect::new(3, 0, 1, 100), INK),
        31,
        "and falls to the one after"
    );
    assert_eq!(
        frame.count(Rect::new(4, 0, 1, 100), INK),
        1,
        "a gap after it joins nothing"
    );

    let thick = Series::new(
        "receive",
        INK,
        Look::Steps {
            width: 1.0,
            thickness: 2,
            least: 1,
        },
        &points[6..],
    );
    let frame = painted_series(&chart, &[thick]);
    assert_eq!(
        frame.count(Rect::new(0, 0, 10, 100), INK),
        4,
        "a thicker trace is two pixels each way"
    );
    assert_eq!(
        frame.count(Rect::new(6, 79, 2, 2), INK),
        4,
        "growing up and to the right"
    );
}

#[test]
fn marks_stand_at_each_values_height_and_nothing_under_them() {
    let chart = plain(Rect::new(0, 0, 10, 100));
    let points = [(2.0, 0.5)];
    let marks = Series::new(
        "sent",
        OTHER,
        Look::Marks {
            width: 1.0,
            thickness: 2,
            least: 1,
        },
        &points,
    );
    let frame = painted_series(&chart, &[marks]);
    assert_eq!(frame.count(Rect::new(2, 0, 1, 100), OTHER), 2);
    assert_eq!(frame.pixel(2, 50), OTHER);
}

#[test]
fn pointing_at_a_line_reports_the_line_and_the_value_nearest() {
    let chart = chart();
    let points = [(1.0, 20.0), (5.0, 60.0), (9.0, 30.0)];
    let one = Series::new(
        "Weight",
        INK,
        Look::Line {
            width: 1.8,
            dots: 2.2,
        },
        &points,
    );
    let (x, y) = chart.place(5.0, 60.0);
    let mut nodes = Hierarchy::new();
    assert_eq!(
        chart.inspect(&mut nodes, x, y, "Values over time", false, &[]),
        Some(Part::Plot)
    );
    assert!(series::inspect(&chart, &mut nodes, (x, y), &[one], 64, &[]));
    let payload = nodes.finish(x, y).expect("every level holds the point");
    let roles: Vec<&str> = payload.nodes.iter().map(|node| node.role).collect();
    assert_eq!(roles, [ROLE, PLOT_ROLE, series::ROLE, series::POINT_ROLE]);
    assert!(
        payload.nodes[2].region.spans.len() > 1,
        "the line, not its box"
    );
    assert!(
        payload.nodes[3].label.starts_with("60 at 5"),
        "{}",
        payload.nodes[3].label
    );
    assert!(payload.nodes[0].sources.contains(&DRAW));

    let mut away = Hierarchy::new();
    let corner = (
        f64::from(chart.plot.right() - 2),
        f64::from(chart.plot.y + 2),
    );
    chart.inspect(
        &mut away,
        corner.0,
        corner.1,
        "Values over time",
        false,
        &[],
    );
    assert!(!series::inspect(&chart, &mut away, corner, &[one], 64, &[]));
    let mut axis = Hierarchy::new();
    let label = (
        f64::from(chart.gutter.x + 3),
        f64::from(chart.gutter.centre_y()),
    );
    assert_eq!(
        chart.inspect(&mut axis, label.0, label.1, "Values", false, &[]),
        Some(Part::Gutter)
    );
    let payload = axis.finish(label.0, label.1).expect("on the gutter");
    assert_eq!(payload.nodes[1].role, AXIS_ROLE);
    assert_eq!(payload.nodes[1].label, "Value axis");
}

#[test]
fn the_regions_of_a_long_line_are_merged_but_never_lose_what_was_drawn() {
    let chart = plain(Rect::new(0, 0, 300, 100));
    let points: Vec<(f64, f64)> = (0..=100)
        .map(|index| {
            (
                f64::from(index) / 10.0,
                (f64::from(index) / 7.0).sin() * 0.4 + 0.5,
            )
        })
        .collect();
    let line = Series::new("wave", INK, Look::line(1.8), &points);
    let fine = series::regions(&chart, &line, series::REACH, 10_000);
    let coarse = series::regions(&chart, &line, series::REACH, 16);
    assert!(fine.len() > 16 && coarse.len() <= 16);
    for piece in &fine {
        assert!(
            coarse.iter().any(|big| big.union(*piece) == *big),
            "{piece:?} fell out of the merged answer"
        );
    }
}

#[test]
fn the_nearest_moment_is_read_along_the_bottom_only() {
    let chart = plain(Rect::new(0, 0, 100, 100));
    let first = [(1.0, 0.1), (6.0, 0.9)];
    let second = [(3.0, 0.5)];
    let both = [
        Series::new("a", INK, Look::line(1.0), &first),
        Series::new("b", OTHER, Look::line(1.0), &second),
    ];
    assert_eq!(
        series::nearest_along(&chart, &both, chart.x.place(2.4)),
        Some(3.0)
    );
    assert_eq!(
        series::nearest_along(&chart, &both, chart.x.place(5.0)),
        Some(6.0)
    );
    assert_eq!(series::nearest_along(&chart, &[], 10.0), None);
}

fn reading() -> Readout {
    Readout {
        heading: Some("Sun 4 Oct 2026 13:00".to_owned()),
        lead: None,
        rows: vec![
            Row::keyed(INK, "Weight", "81.4"),
            Row::keyed(OTHER, "Goal", "\u{2014}").coloured(theme::role_text_muted()),
        ],
    }
}

#[test]
fn a_readout_stands_in_the_corner_away_from_the_pointer() {
    let plot = Rect::new(0, 0, 300, 200);
    let near = readout::lay_out(
        &text(),
        &reading(),
        Anchor::Corner {
            area: plot,
            pointer: (20, 20),
        },
        ReadoutStyle::standard(),
    );
    assert!(near.area.x > plot.centre_x() && near.area.y > plot.centre_y());
    let far = readout::lay_out(
        &text(),
        &reading(),
        Anchor::Corner {
            area: plot,
            pointer: (280, 180),
        },
        ReadoutStyle::standard(),
    );
    assert!(far.area.right() < plot.centre_x() && far.area.bottom() < plot.centre_y());
    assert!(near.area.width >= ReadoutStyle::standard().least_width);
}

#[test]
fn a_readout_beside_its_guide_stays_off_it_and_inside_the_window() {
    let within = Rect::new(0, 0, 300, 200);
    let lay = |x: i32, side: Side| {
        readout::lay_out(
            &text(),
            &reading(),
            Anchor::Beside {
                guide: Rect::new(x, 20, 1, 150),
                side,
                top: Some(28),
                bottom: 0,
                within,
            },
            ReadoutStyle::bevelled(),
        )
    };
    let left = lay(40, Side::Right);
    assert!(left.area.x > 40, "right of a guide near the left edge");
    let right = lay(290, Side::Right);
    assert!(right.area.right() < 290, "left of one near the right edge");
    assert!(right.area.x >= within.x);
    let roomier = lay(200, Side::Roomier);
    assert!(roomier.area.right() < 200, "on the side with more room");
    assert_eq!(left.area.y, 28);
    let rising = readout::lay_out(
        &text(),
        &reading(),
        Anchor::Beside {
            guide: Rect::new(40, 20, 1, 150),
            side: Side::Roomier,
            top: None,
            bottom: 170,
            within,
        },
        ReadoutStyle::bevelled(),
    );
    assert_eq!(rising.area.bottom(), 170, "grown up from the bottom");
}

#[test]
fn a_readout_of_one_width_shrinks_to_the_roomier_side_rather_than_leave_it() {
    let within = Rect::new(8, 36, 544, 312);
    let style = ReadoutStyle {
        width: Some(300),
        ..ReadoutStyle::bevelled()
    };
    for x in [20, 120, 278, 300, 420, 540] {
        let guide = Rect::new(x, 60, 1, 200);
        let box_ = readout::lay_out(
            &text(),
            &reading(),
            Anchor::Beside {
                guide,
                side: Side::Roomier,
                top: Some(68),
                bottom: 0,
                within,
            },
            style,
        );
        let area = box_.area;
        assert_eq!(
            area.intersect(within),
            area,
            "{area:?} left {within:?} beside {x}"
        );
        assert!(
            area.right() <= guide.x || area.x >= guide.right(),
            "{area:?} stands over the line at {x}"
        );
        assert!(area.width <= 300);
    }
}

#[test]
fn a_readout_says_each_line_with_its_key_and_answers_for_it() {
    let box_ = readout::lay_out(
        &text(),
        &reading(),
        Anchor::Corner {
            area: Rect::new(0, 0, 300, 200),
            pointer: (290, 190),
        },
        ReadoutStyle::standard(),
    );
    let frame = frame(|canvas| box_.paint(canvas, &text()));
    assert!(
        frame.count(box_.area, theme::role_dialog()) > 100,
        "the face"
    );
    assert!(frame.count(box_.area, INK) >= 10, "the first key");
    assert!(frame.count(box_.area, OTHER) >= 10, "and the second");
    let (line, _) = box_.rows().nth(1).expect("a second row");
    let mut nodes = Hierarchy::new();
    let (x, y) = (f64::from(line.x + 2), f64::from(line.centre_y()));
    assert!(box_.inspect(&mut nodes, x, y, DRAW));
    let payload = nodes.finish(x, y).expect("on the readout");
    assert_eq!(payload.nodes[0].role, readout::ROLE);
    assert_eq!(payload.nodes[0].label, "Sun 4 Oct 2026 13:00");
    assert_eq!(payload.nodes[1].label, "Goal: \u{2014}");
}

#[test]
fn a_striped_readout_has_a_lead_line_a_divider_and_notes() {
    let style = ReadoutStyle {
        divider: Some(theme::role_divider()),
        stripe: Some(0xff20_252e),
        width: Some(240),
        value_width: Some(84),
        ..ReadoutStyle::bevelled()
    };
    let readout = Readout {
        heading: Some("CPU usage \u{2014} 7 seconds ago".to_owned()),
        lead: Some("Total: 35%".to_owned()),
        rows: vec![
            Row::new("firefox (11)", "30%"),
            Row::new("seedterm (12)", "5%"),
            Row::note("And 3 more"),
        ],
    };
    let box_ = readout::lay_out(
        &text(),
        &readout,
        Anchor::Beside {
            guide: Rect::new(20, 0, 1, 200),
            side: Side::Roomier,
            top: Some(10),
            bottom: 0,
            within: Rect::new(0, 0, 320, 200),
        },
        style,
    );
    assert_eq!(box_.area.width, 240);
    let frame = frame(|canvas| box_.paint(canvas, &text()));
    let (second, _) = box_.rows().nth(1).expect("a second row");
    assert!(
        frame.count(second, 0xff20_252e) > 20,
        "every other row is striped"
    );
    assert!(
        frame.count(box_.area, theme::role_divider()) >= 2 * 100,
        "under the heading and the lead"
    );
}

#[test]
fn a_legend_names_every_series_and_counts_what_has_no_room() {
    let text = text();
    let names = ["Current account", "Savings", "Pension", "Total"];
    let wide = legend::lay_out(
        &text,
        Rect::new(0, 0, 400, 18),
        &names,
        theme::small_text_size(),
    );
    assert_eq!(wide.entries.len(), 4);
    assert_eq!(wide.left_out, 0);
    for pair in wide.entries.windows(2) {
        assert!(pair[0].area.right() < pair[1].area.x, "entries stand apart");
    }
    let narrow = legend::lay_out(
        &text,
        Rect::new(0, 0, 90, 18),
        &names,
        theme::small_text_size(),
    );
    assert!(narrow.entries.len() < 4);
    assert_eq!(narrow.entries.len() + narrow.left_out, 4);
    let alone = legend::lay_out(
        &text,
        Rect::new(0, 0, 400, 18),
        &["Weight"],
        theme::small_text_size(),
    );
    assert!(alone.entries.is_empty(), "one line needs no key");
    let entry = &wide.entries[1];
    assert_eq!(wide.entry_at(f64::from(entry.area.x + 2), 9.0), Some(1));
    let mut nodes = Hierarchy::new();
    assert!(wide.inspect(&mut nodes, f64::from(entry.area.x + 2), 9.0, &names, &[]));
}

#[test]
fn an_even_legend_keeps_its_entries_still_whatever_they_say() {
    let text = text();
    let strip = Rect::new(10, 0, 300, 18);
    let short = legend::lay_out_even(&text, strip, &["In 1 B/s", "Out 2 B/s"], 11.0);
    let long = legend::lay_out_even(&text, strip, &["In 1.5 MB/s · 3.2 GB", "Out 2 B/s"], 11.0);
    assert_eq!(
        short.entries[1].area.x, long.entries[1].area.x,
        "the second does not move"
    );
    assert_eq!(short.entries[1].area.x, 160);
    assert!(short.entries[0].area.right() < short.entries[1].area.x);
    assert!(legend::lay_out_even(&text, strip, &["alone"], 11.0)
        .entries
        .is_empty());
}

#[test]
fn a_series_may_overhang_its_plot_but_never_its_frame() {
    let flush = chart();
    assert_eq!(flush.series_area(), flush.plot, "no overhang is the plot");
    let style = ChartStyle {
        inset: (5, 5),
        overhang: 4,
        ..style()
    };
    let wide = Chart::lay_out(
        Rect::new(10, 10, 300, 180),
        Axis::plain(Span::new(0.0, 10.0), "Time"),
        Axis::plain(Span::new(0.0, 1.0), "Share"),
        false,
        0,
        &style,
    );
    assert_eq!(
        wide.series_area(),
        wide.frame.inset(1),
        "only as far as the frame's inside"
    );
    let points = [(0.0, 0.0), (10.0, 0.0)];
    let floor = Series::new("floor", INK, Look::line(3.0), &points);
    let frame = painted_series(&wide, &[floor]);
    assert_eq!(
        frame.pixel(100, wide.plot.bottom()),
        INK,
        "the line keeps its width below the floor"
    );
}

#[test]
fn a_value_is_said_in_the_windows_own_words_or_left_unsaid() {
    let chart = chart();
    let points = [(1.0, 20.0), (5.0, 60.0)];
    let one = Series::new("Throughput", INK, Look::line(1.8), &points);
    let (x, y) = chart.place(5.0, 60.0);
    let mut said = Hierarchy::new();
    assert!(series::inspect_with(
        &chart,
        &mut said,
        (x, y),
        &[one],
        64,
        &[],
        &|_, value| { Some(format!("{value} kB/s")) }
    ));
    let said = said.finish(x, y).expect("on the line");
    assert_eq!(
        said.nodes.last().map(|node| node.label.as_str()),
        Some("60 kB/s")
    );
    let mut unsaid = Hierarchy::new();
    assert!(series::inspect_with(
        &chart,
        &mut unsaid,
        (x, y),
        &[one],
        64,
        &[],
        &|_, _| None
    ));
    let unsaid = unsaid.finish(x, y).expect("on the line");
    assert_eq!(
        unsaid.nodes.last().map(|node| node.role),
        Some(series::ROLE)
    );
}

#[test]
fn a_titled_chart_names_its_title_row_by_the_title() {
    let chart = chart().titled("Throughput");
    let (x, y) = (
        f64::from(chart.title.x + 2),
        f64::from(chart.title.centre_y()),
    );
    let mut nodes = Hierarchy::new();
    chart.inspect(&mut nodes, x, y, "In 1 kB/s · Out 2 kB/s", false, &[]);
    let payload = nodes.finish(x, y).expect("on the title");
    assert_eq!(payload.nodes[0].label, "In 1 kB/s · Out 2 kB/s");
    assert_eq!(payload.nodes[1].label, "Throughput");
}

#[test]
fn a_faded_series_is_nearer_its_ground_and_still_opaque() {
    let chart = chart();
    let faded = chart.faded(INK);
    assert_eq!(faded >> 24, 0xff);
    let distance = |one: u32, two: u32| {
        (0..3)
            .map(|shift| ((one >> (shift * 8)) & 0xff).abs_diff((two >> (shift * 8)) & 0xff))
            .sum::<u32>()
    };
    assert!(distance(faded, chart.plot_face()) < distance(INK, chart.plot_face()));
}

#[test]
fn the_frame_can_be_painted_around_a_plot_something_else_fills() {
    const PICTURE: u32 = 0xff12_3456;
    let style = ChartStyle {
        frame: FrameLook::Flat { edge: Some(OTHER) },
        face: CAP,
        ..style()
    };
    let chart = Chart::lay_out(
        Rect::new(10, 10, 300, 180),
        Axis::plain(Span::new(0.0, 10.0), "x").labelled(Labels::Outside),
        Axis::plain(Span::new(0.0, 100.0), "y").labelled(Labels::Outside),
        false,
        0,
        &style,
    );
    let plot = chart.plot;
    assert!(plot.width > 0 && plot.height > 0);
    let whole = frame(|canvas| chart.paint_frame(canvas, &text(), Some("Title")));
    let around = frame(|canvas| {
        canvas.fill(plot, PICTURE);
        chart.paint_frame_around_plot(canvas, &text(), Some("Title"));
    });
    assert_eq!(
        around.count(plot, PICTURE),
        (plot.width * plot.height) as usize
    );
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if !plot.holds_pixel(x, y) {
                assert_eq!(around.pixel(x, y), whole.pixel(x, y), "({x}, {y})");
            }
        }
    }
}

#[test]
fn text_behind_a_readout_cannot_be_selected() {
    let text = Text::new().unwrap();
    let readout = Readout {
        heading: Some("Now".to_owned()),
        ..Readout::default()
    };
    let size = (300, 200);
    let covered = readout::lay_out(
        &text,
        &readout,
        Anchor::Corner {
            area: Rect::new(0, 0, size.0, size.1),
            pointer: (0, 0),
        },
        ReadoutStyle::standard(),
    );
    let reaches = |shown: bool| {
        let mut bytes = vec![0; (size.0 * size.1 * 4) as usize];
        let ((), record) = crate::shown_text::recording(Vec::new(), (1, size), || {
            let mut canvas = Canvas::new(&mut bytes, size.0, size.1, 1);
            // Wider than the readout's own words, so its far end shows what
            // is behind it.
            text.draw_in(
                &mut canvas,
                covered.area,
                Align::Right,
                "behind",
                12.0,
                0xffff_ffff,
            );
            if shown {
                covered.paint(&mut canvas, &text);
            }
        });
        seeddesk_ui::shown_text::TextSelection::over_text(
            &record,
            (covered.area.right() - 8) as f32,
            covered.area.centre_y() as f32,
            false,
        )
    };
    assert!(reaches(false));
    assert!(!reaches(true));
}
