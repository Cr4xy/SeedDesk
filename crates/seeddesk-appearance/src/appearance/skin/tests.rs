//! What the skins draw, written down by a painter that only records.

use super::super::theme::{CornerStyle, FaceRole, Shadow, Shape, Skins, Theme};
use super::*;

fn colour(level: u8) -> Color {
    Color::rgb(level, level, level)
}

fn area() -> Area {
    Area::new(10, 20, 100, 40)
}

pub(super) fn recorded(draw: impl FnOnce(&mut Recording)) -> Vec<Op> {
    let mut recording = Recording::new();
    draw(&mut recording);
    recording.ops
}

pub(super) struct AdoptedGuard(crate::appearance::Snapshot);

impl AdoptedGuard {
    pub(super) fn capture() -> Self {
        Self(crate::appearance::current())
    }
}

impl Drop for AdoptedGuard {
    fn drop(&mut self) {
        crate::appearance::adopt(self.0.clone());
    }
}

fn rect_inside(inner: Area, outer: Area) -> bool {
    inner.x >= outer.x
        && inner.right() <= outer.right()
        && inner.y >= outer.y
        && inner.bottom() <= outer.bottom()
}

fn close_control(area: Area, look: Look, state: State) -> TitleControl {
    TitleControl {
        area,
        icon: Icon::Close,
        look,
        state,
    }
}

fn bevel(width: f32) -> Bevel {
    Bevel {
        width,
        light: colour(200),
        shade: colour(20),
    }
}

fn naming(variant: &str) -> Theme {
    let mut theme = Theme::original();
    theme.skins = Kind::ALL
        .into_iter()
        .fold(Skins::standard(), |skins, kind| {
            skins.with(kind.name(), variant)
        });
    theme
}

#[test]
fn every_kind_has_one_name_a_theme_writes_and_standard_first() {
    let mut names = std::collections::BTreeSet::new();
    for kind in Kind::ALL {
        assert!(names.insert(kind.name()), "{} is named twice", kind.name());
        assert_eq!(Kind::named(kind.name()), Some(kind));
        assert!(
            kind.name()
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
            "{}",
            kind.name()
        );
        assert_eq!(kind.variants().first(), Some(&STANDARD));
        assert_eq!(kind.variant(&Theme::original()), STANDARD);
    }
    assert_eq!(Kind::named("hologram"), None);
}

fn every_kind(theme: &Theme) -> Vec<Vec<Op>> {
    let look = Look::new(Family::Shell)
        .rest(colour(10))
        .hover(colour(20))
        .pressed(colour(30))
        .selected(colour(40))
        .disabled(colour(50))
        .attention(colour(60))
        .edge(1, colour(70))
        .focus(2, colour(80))
        .mark(colour(90));
    let state = State::REST.hovered(true).focused(true).selected(true);
    let control = close_control(area(), look, state);
    vec![
        recorded(|p| button(p, theme, area(), &look, state)),
        recorded(|p| field(p, theme, area(), &look, state)),
        recorded(|p| field::selection(p, theme, area(), &look)),
        recorded(|p| field::caret(p, theme, area(), &look)),
        recorded(|p| check_box(p, theme, area(), &look, state)),
        recorded(|p| switch(p, theme, area(), &look, state)),
        recorded(|p| slider(p, theme, area(), 30, area().inset(10), &look, state)),
        recorded(|p| tab(p, theme, area(), &look, state)),
        recorded(|p| scrollbar(p, theme, area(), area().inset(5), &look, state)),
        recorded(|p| progress(p, theme, area(), 30, &look)),
        recorded(|p| menu_panel(p, theme, area(), &look)),
        recorded(|p| menu_item(p, theme, area(), &look, state)),
        recorded(|p| menu_separator(p, theme, area(), &look)),
        recorded(|p| dialog(p, theme, area(), &look)),
        recorded(|p| tooltip(p, theme, area(), &look)),
        recorded(|p| card(p, theme, area(), &look, state)),
        recorded(|p| title_bar(p, theme, area(), &look, &[control], true)),
        recorded(|p| title_button(p, theme, &control)),
        recorded(|p| focus_border(p, theme, area(), 2, &look)),
        recorded(|p| bar(p, theme, area(), &look)),
        recorded(|p| bar_button(p, theme, area(), &look, state)),
        recorded(|p| notification(p, theme, area(), &look, state, true)),
        recorded(|p| popup(p, theme, area(), &look)),
        recorded(|p| lock_field(p, theme, area(), &look, state)),
        recorded(|p| chat_bubble(p, theme, area(), &look, state)),
        recorded(|p| veil(p, theme, area(), &look, State::REST)),
        recorded(|p| veil(p, theme, area(), &look, State::REST.selected(true))),
        recorded(|p| curtain(p, theme, area(), &look)),
        recorded(|p| capture_outline(p, theme, area(), 3, &look)),
    ]
}

/// A theme may name a variant a later SeedDesk carries, or one nobody ever
/// wrote: every kind then draws exactly what its standard painter draws.
#[test]
fn a_variant_this_build_does_not_carry_draws_standard() {
    let standard = every_kind(&Theme::original());
    assert!(standard.iter().all(|ops| !ops.is_empty()));
    assert_eq!(every_kind(&naming("hologram")), standard);
    assert_eq!(every_kind(&naming(STANDARD)), standard);
}

#[test]
fn a_state_shows_the_first_face_its_look_sets() {
    let look = Look::new(Family::Shell)
        .rest(colour(1))
        .hover(colour(2))
        .selected(colour(3))
        .disabled(colour(4));
    assert_eq!(look.face(State::REST), Some(colour(1)));
    assert_eq!(look.face(State::REST.hovered(true)), Some(colour(2)));
    assert_eq!(
        look.face(State::REST.hovered(true).selected(true)),
        Some(colour(3)),
        "chosen stands over pointed at"
    );
    assert_eq!(
        look.face(State::REST.pressed(true)),
        Some(colour(1)),
        "a state whose face is unset shows the next one down"
    );
    assert_eq!(
        look.face(State::REST.selected(true).disabled(true)),
        Some(colour(4)),
        "disabled stands over everything"
    );
    let bare = Look::new(Family::Shell).hover(colour(2));
    assert_eq!(
        bare.face(State::REST),
        None,
        "an unset resting face draws nothing"
    );
    assert_eq!(bare.shaped(area(), State::REST), None);
    let outlined = bare.edge(1, colour(5));
    assert_eq!(
        outlined
            .shaped(area(), State::REST)
            .map(|shaped| shaped.fill),
        Some(Fill::Solid(Color::TRANSPARENT)),
        "an outline with no face is drawn as that outline alone"
    );
}

/// The shell's panels were a plate and the four bands of its outline; a plain
/// look hands a painter exactly that box, which every painter can draw with
/// fills alone.
#[test]
fn a_plain_look_draws_a_plain_box_its_painter_can_lay_down_as_fills() {
    let look = Look::new(Family::Shell).rest(colour(5)).edge(1, colour(6));
    let ops = recorded(|p| menu_panel(p, &Theme::original(), area(), &look));
    let [Op::Shaped(Part::Ground, shaped)] = ops.as_slice() else {
        panic!("{ops:?}");
    };
    assert!(shaped.is_plain());
    assert_eq!(shaped.fill, Fill::Solid(colour(5)));
    assert_eq!(shaped.edge, Some(Edge::new(1.0, colour(6))));

    let rounded = look.corners(Corners::themed(&Shape::ORIGINAL, 6));
    let ops = recorded(|p| menu_panel(p, &Theme::original(), area(), &rounded));
    let [Op::Shaped(_, shaped)] = ops.as_slice() else {
        panic!("{ops:?}");
    };
    assert!(!shaped.is_plain());
}

#[test]
fn the_shell_s_check_box_is_its_outline_and_a_square_inside_it() {
    let look = Look::new(Family::Shell)
        .edge(1, colour(6))
        .mark(colour(7))
        .disabled(colour(8));
    let box_area = Area::new(0, 0, 14, 14);
    let theme = Theme::original();
    let checked = recorded(|p| check_box(p, &theme, box_area, &look, State::REST.selected(true)));
    let mut expected: Vec<Op> = box_area
        .edges(1)
        .into_iter()
        .map(|band| Op::Fill(Part::Edge, band, colour(6)))
        .collect();
    expected.push(Op::Fill(Part::Mark, Area::new(4, 4, 6, 6), colour(7)));
    assert_eq!(checked, expected);
    let dimmed = recorded(|p| {
        check_box(
            p,
            &theme,
            box_area,
            &look,
            State::REST.selected(true).disabled(true),
        );
    });
    assert!(dimmed
        .iter()
        .all(|op| matches!(op, Op::Fill(_, _, c) if *c == colour(8))));
    let unchecked = recorded(|p| check_box(p, &theme, box_area, &look, State::REST));
    assert_eq!(unchecked.len(), 4, "an unchecked box is its outline alone");
}

/// The order a title bar is laid down in is what lets its line cross the
/// whole strip and its marks stand on the buttons.
#[test]
fn a_title_bar_lays_its_face_buttons_line_and_marks_down_in_that_order() {
    let plate = Look::new(Family::Shell).rest(colour(1)).edge(1, colour(2));
    let button = Look::new(Family::Shell)
        .rest(colour(1))
        .hover(colour(3))
        .mark(colour(4));
    let control = close_control(Area::new(76, 20, 34, 30), button, State::REST.hovered(true));
    let bar_area = Area::new(10, 20, 100, 30);
    let theme = Theme::original();
    let ops = recorded(|p| title_bar(p, &theme, bar_area, &plate, &[control], true));
    assert_eq!(
        ops,
        vec![
            Op::Shaped(Part::Ground, Shaped::plain(bar_area, colour(1))),
            Op::Shaped(Part::Ground, Shaped::plain(control.area, colour(3))),
            Op::Fill(Part::Edge, Area::new(10, 49, 100, 1), colour(2)),
            Op::Icon(Part::Mark, control.area, Icon::Close, colour(4)),
        ]
    );
    let shed = recorded(|p| title_bar(p, &theme, bar_area, &plate, &[control], false));
    assert_eq!(
        shed,
        ops[..3],
        "a scene that cannot afford marks keeps the rest"
    );
}

#[test]
fn a_focus_ring_stands_just_outside_its_window() {
    let window = Area::new(100, 100, 50, 40);
    let bands = focus_bands(window, 2);
    assert_eq!(bands[0], Area::new(98, 98, 54, 2));
    assert_eq!(bands[1], Area::new(98, 140, 54, 2));
    assert_eq!(bands[2], Area::new(98, 100, 2, 40));
    assert_eq!(bands[3], Area::new(150, 100, 2, 40));
}

#[test]
fn a_shadow_nobody_can_see_casts_nothing_and_corners_follow_the_theme() {
    assert_eq!(Glow::of(Shadow::NONE), None);
    let glow = Glow::of(Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 1,
        color: Color::rgba(0, 0, 0, 96),
    })
    .expect("a visible shadow");
    assert_eq!(glow.offset, [0.0, 4.0]);
    assert_eq!(glow.blur, 12.0);
    let shaped = |corners, cut_percent| Shape {
        corners,
        cut_percent,
        ..Shape::ORIGINAL
    };
    assert_eq!(Corners::themed(&Shape::ORIGINAL, 0), Corners::SQUARE);
    assert_eq!(
        Corners::themed(&shaped(CornerStyle::Square, 60), 8),
        Corners::SQUARE
    );
    assert_eq!(
        Corners::themed(&shaped(CornerStyle::Cut, 100), 8),
        Corners::all(Corner::Cut(8.0))
    );
    // One depth cuts every family alike: a cut reaches the same share of
    // each radius, however large the family's radii are.
    let cut = shaped(CornerStyle::Cut, 50);
    assert_eq!(Corner::themed(&cut, 18.0), Corner::Cut(9.0));
    assert_eq!(Corner::themed(&cut, 4.0), Corner::Cut(2.0));
    assert_eq!(Corner::themed(&cut, 0.0), Corner::Square);
    let scoop = shaped(CornerStyle::Scoop, 75);
    assert_eq!(Corner::themed(&scoop, 12.0), Corner::Scoop(9.0));
    assert_eq!(
        Corners::themed(&shaped(CornerStyle::Scoop, 100), 8),
        Corners::all(Corner::Scoop(8.0))
    );
    assert_eq!(Corner::themed(&scoop, 0.0), Corner::Square);
    assert_eq!(
        Corner::themed(&shaped(CornerStyle::Round, 50), 18.0),
        Corner::Round(18.0)
    );
    assert!(shaped(CornerStyle::Cut, 24).validate().is_err());
    assert!(shaped(CornerStyle::Cut, 101).validate().is_err());
    assert!(cut.validate().is_ok());
    assert_eq!(
        Corners::all(Corner::Round(6.0)).only([true, true, false, false]),
        Corners([
            Corner::Round(6.0),
            Corner::Round(6.0),
            Corner::Square,
            Corner::Square
        ])
    );
    assert!(Corners::all(Corner::Round(0.0)).is_square());
}

#[test]
fn an_outline_is_four_bands_inside_its_box_top_bottom_left_right() {
    assert_eq!(
        Area::new(0, 0, 10, 6).edges(1),
        [
            Area::new(0, 0, 10, 1),
            Area::new(0, 5, 10, 1),
            Area::new(0, 0, 1, 6),
            Area::new(9, 0, 1, 6),
        ]
    );
    assert_eq!(Area::new(0, 0, 6, 6).inset(4), Area::new(4, 4, 0, 0));
}

fn naming_one(kind: Kind, variant: &str) -> Theme {
    let mut theme = Theme::original();
    theme.skins = Skins::standard().with(kind.name(), variant);
    theme
}

fn filled(ops: &[Op]) -> Vec<Area> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Fill(_, area, _) => Some(*area),
            Op::Shaped(_, shaped) => Some(shaped.area),
            _ => None,
        })
        .collect()
}

/// What the shell drew before its veils, curtains and capture outlines had
/// skins is exactly what their standard skins draw: one rectangle of the
/// dim, one of the curtain, and a frame whose corners are drawn once.
#[test]
fn the_covers_standard_skins_draw_what_the_shell_always_drew() {
    let theme = Theme::original();
    let look = Look::new(Family::Shell)
        .rest(colour(1))
        .selected(colour(2))
        .mark(colour(3));
    assert_eq!(
        recorded(|p| veil(p, &theme, area(), &look, State::REST)),
        vec![Op::Fill(Part::Ground, area(), colour(1))]
    );
    assert_eq!(
        recorded(|p| veil(p, &theme, area(), &look, State::REST.selected(true))),
        vec![Op::Fill(Part::Ground, area(), colour(2))],
        "what a veil lets through is lit in its selected face"
    );
    assert_eq!(
        recorded(|p| curtain(p, &theme, area(), &look)),
        vec![Op::Fill(Part::Ground, area(), colour(1))]
    );
    assert_eq!(
        recorded(|p| capture_outline(p, &theme, area(), 3, &look)),
        vec![
            Op::Fill(Part::Edge, Area::new(10, 20, 100, 3), colour(1)),
            Op::Fill(Part::Edge, Area::new(10, 57, 100, 3), colour(1)),
            Op::Fill(Part::Edge, Area::new(10, 23, 3, 34), colour(1)),
            Op::Fill(Part::Edge, Area::new(107, 23, 3, 34), colour(1)),
        ]
    );
    assert_eq!(
        frame_bands(area(), 3).to_vec(),
        filled(&recorded(|p| capture_outline(p, &theme, area(), 3, &look)))
    );
    // A frame too small for its bands is as thick as it is small, and the
    // sides that have no room left are not drawn at all.
    assert_eq!(
        recorded(|p| capture_outline(p, &theme, Area::new(0, 0, 10, 2), 3, &look)),
        vec![
            Op::Fill(Part::Edge, Area::new(0, 0, 10, 2), colour(1)),
            Op::Fill(Part::Edge, Area::new(0, 0, 10, 2), colour(1)),
        ]
    );
    assert!(recorded(|p| capture_outline(p, &theme, area(), 0, &look)).is_empty());
}

#[test]
fn the_ring_reading_and_cover_variants_each_draw_something_of_their_own() {
    let look = Look::new(Family::Shell)
        .rest(colour(1))
        .selected(colour(2))
        .mark(colour(3));
    let wide = Area::new(0, 0, 200, 120);
    let draw = |kind: Kind, theme: &Theme| -> Vec<Op> {
        match kind {
            Kind::FocusBorder => recorded(|p| focus_border(p, theme, wide, 2, &look)),
            Kind::CaptureOutline => recorded(|p| capture_outline(p, theme, wide, 3, &look)),
            Kind::Progress => recorded(|p| progress(p, theme, Area::new(0, 0, 200, 3), 100, &look)),
            Kind::Veil => recorded(|p| veil(p, theme, wide, &look, State::REST)),
            _ => recorded(|p| curtain(p, theme, wide, &look)),
        }
    };
    for (kind, variant) in [
        (Kind::FocusBorder, BRACKETS),
        (Kind::CaptureOutline, BRACKETS),
        (Kind::Progress, SEGMENTED),
        (Kind::Veil, SCANLINES),
        (Kind::Curtain, GRID),
        (Kind::Curtain, SEIGAIHA),
    ] {
        assert!(kind.variants().contains(&variant));
        let chosen = naming_one(kind, variant);
        assert_eq!(kind.variant(&chosen), variant);
        assert_ne!(
            draw(kind, &chosen),
            draw(kind, &Theme::original()),
            "{} drawn {variant} looks like standard",
            kind.name()
        );
    }
}

#[test]
fn wide_focus_brackets_keep_the_same_pixels_in_high_contrast() {
    let _guard = AdoptedGuard::capture();
    let mut theme = naming_one(Kind::FocusBorder, BRACKETS);
    theme.name = "corners".into();
    let look = Look::new(Family::Shell).rest(colour(1));
    let window = Area::new(100, 100, 200, 120);
    let pixels = |contrast| {
        let mut snapshot = crate::appearance::Snapshot::default();
        snapshot.preferences.high_contrast = contrast;
        crate::appearance::adopt(snapshot);
        let mut covered = std::collections::BTreeSet::new();
        for op in recorded(|p| focus_border(p, &theme, window, 3, &look)) {
            let Op::Fill(Part::Edge, band, _) = op else {
                panic!("unexpected focus decoration: {op:?}");
            };
            if contrast {
                assert!(band.width.min(band.height) <= 2);
            }
            for y in band.y..band.bottom() {
                for x in band.x..band.right() {
                    assert!(covered.insert((x, y)), "overlap at ({x}, {y})");
                }
            }
        }
        covered
    };
    let ordinary = pixels(false);
    assert!(ordinary.contains(&(97, 97)));
    assert!(!ordinary.contains(&(200, 97)));
    assert_eq!(ordinary, pixels(true));
}

#[test]
fn brackets_mark_the_corners_of_a_ring_or_a_frame_and_nothing_between() {
    let look = Look::new(Family::Shell).rest(colour(1));
    let window = Area::new(100, 100, 200, 120);
    let ring = filled(&recorded(|p| {
        focus_border(
            p,
            &naming_one(Kind::FocusBorder, BRACKETS),
            window,
            2,
            &look,
        );
    }));
    assert_eq!(ring.len(), 8);
    let outer = Area::new(98, 98, 204, 124);
    let covers = |x: i32, y: i32| {
        ring.iter()
            .any(|band| band.x <= x && x < band.right() && band.y <= y && y < band.bottom())
    };
    for (x, y) in [(98, 98), (301, 98), (301, 221), (98, 221)] {
        assert!(covers(x, y), "the corner at ({x}, {y}) is bracketed");
    }
    assert!(
        !covers(200, 98) && !covers(98, 160),
        "the middle of a side is open"
    );
    for band in &ring {
        assert!(
            !rect_inside(*band, window),
            "a bracket keeps off the window: {band:?}"
        );
        assert!(rect_inside(*band, outer));
    }

    let frame = filled(&recorded(|p| {
        capture_outline(
            p,
            &naming_one(Kind::CaptureOutline, BRACKETS),
            window,
            3,
            &look,
        );
    }));
    assert_eq!(frame.len(), 8);
    assert!(frame.iter().all(|band| rect_inside(*band, window)));
    // A frame too small for brackets closes rather than overlaps.
    let small = Area::new(0, 0, 8, 8);
    let closed = filled(&recorded(|p| {
        capture_outline(
            p,
            &naming_one(Kind::CaptureOutline, BRACKETS),
            small,
            2,
            &look,
        );
    }));
    let mut covered = std::collections::BTreeMap::<(i32, i32), u32>::new();
    for band in closed {
        for y in band.y..band.bottom() {
            for x in band.x..band.right() {
                *covered.entry((x, y)).or_default() += 1;
            }
        }
    }
    assert!(covered.values().all(|count| *count == 1), "{covered:?}");
    assert_eq!(covered.len(), 8 * 8 - 4 * 4, "the whole two-deep frame");
}

#[test]
fn a_segmented_reading_fills_the_same_length_in_blocks() {
    let look = Look::new(Family::Shell).mark(colour(3));
    let track = Area::new(10, 50, 100, 4);
    let blocks = filled(&recorded(|p| {
        progress(p, &naming_one(Kind::Progress, SEGMENTED), track, 37, &look);
    }));
    // Blocks twice as long as the track is deep, half its depth apart, the
    // last one cut where the 37 pixels done end.
    assert_eq!(
        blocks,
        vec![
            Area::new(10, 50, 8, 4),
            Area::new(20, 50, 8, 4),
            Area::new(30, 50, 8, 4),
            Area::new(40, 50, 7, 4),
        ]
    );
    assert!(recorded(|p| {
        progress(p, &naming_one(Kind::Progress, SEGMENTED), track, 0, &look);
    })
    .is_empty());
}

/// Scanlines stripe the dim on rows counted from the surface's origin, so a
/// veil laid in pieces is striped as one; what it lets through is not.
#[test]
fn scanlines_stripe_the_dim_on_the_surface_s_rows_and_spare_what_is_chosen() {
    let theme = naming_one(Kind::Veil, SCANLINES);
    let look = Look::new(Family::Shell).rest(colour(1)).selected(colour(2));
    let piece = Area::new(0, 6, 40, 10);
    let ops = recorded(|p| veil(p, &theme, piece, &look, State::REST));
    assert_eq!(ops[0], Op::Fill(Part::Ground, piece, colour(1)));
    let stripes = ops[1..]
        .iter()
        .map(|op| match op {
            Op::Fill(Part::State, area, color) if *color == colour(1) => area.y,
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(stripes, vec![7, 11, 15], "every fourth row of the surface");
    assert_eq!(
        recorded(|p| veil(p, &theme, piece, &look, State::REST.selected(true))),
        vec![Op::Fill(Part::Ground, piece, colour(2))]
    );
}

/// A frosted veil is a backdrop blurring by its look's blur under its dim;
/// what it lets through stays clear, and without a blur it is the plain dim.
#[test]
fn a_frosted_veil_is_a_backdrop_under_its_dim_and_spares_what_is_chosen() {
    let theme = naming_one(Kind::Veil, FROSTED);
    assert!(Kind::Veil.variants().contains(&FROSTED));
    let look = Look::new(Family::Shell)
        .rest(colour(1))
        .selected(colour(2))
        .blur(14.0);
    let piece = Area::new(0, 6, 40, 10);
    assert_eq!(
        recorded(|p| veil(p, &theme, piece, &look, State::REST)),
        vec![Op::Backdrop(
            Part::Ground,
            piece,
            Corners::SQUARE,
            14.0,
            colour(1)
        )]
    );
    assert_eq!(
        recorded(|p| veil(p, &theme, piece, &look, State::REST.selected(true))),
        vec![Op::Fill(Part::Ground, piece, colour(2))],
        "what a frosted veil lets through is lit, not blurred"
    );
    assert_eq!(
        recorded(|p| veil(p, &theme, piece, &look.blur(0.0), State::REST)),
        recorded(|p| veil(p, &Theme::original(), piece, &look, State::REST)),
        "a frosted veil the theme gives no blur is the standard dim"
    );
}

/// A ruled curtain is its opaque sheet whole, first, with the rules on it:
/// whatever a theme rules it with, nothing of the session shows.
#[test]
fn a_ruled_curtain_lays_its_whole_sheet_first() {
    let theme = naming_one(Kind::Curtain, GRID);
    let look = Look::new(Family::Shell).rest(colour(1)).mark(colour(3));
    let screen = Area::new(1920, 0, 100, 90);
    let ops = recorded(|p| curtain(p, &theme, screen, &look));
    assert_eq!(ops[0], Op::Fill(Part::Ground, screen, colour(1)));
    let rules = ops[1..]
        .iter()
        .map(|op| match op {
            Op::Fill(Part::Mark, area, color) if *color == colour(3) => *area,
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rules,
        vec![
            Area::new(1920, 0, 1, 90),
            Area::new(1960, 0, 1, 90),
            Area::new(2000, 0, 1, 90),
            Area::new(1920, 0, 100, 1),
            Area::new(1920, 40, 100, 1),
            Area::new(1920, 80, 100, 1),
        ]
    );
}

#[test]
fn a_glowing_ring_casts_from_every_band_under_the_ring() {
    let glow = Glow::of(Shadow {
        offset: [0, 0],
        blur: 6,
        spread: 0,
        color: Color::rgba(0, 200, 255, 160),
    });
    let look = Look::new(Family::Shell).rest(colour(1)).glow(glow);
    let window = Area::new(100, 100, 50, 40);
    let ops = recorded(|p| focus_border(p, &Theme::original(), window, 2, &look));
    assert_eq!(ops.len(), 8);
    for (op, band) in ops[..4].iter().zip(focus_bands(window, 2)) {
        let Op::Shaped(Part::Edge, shaped) = op else {
            panic!("{op:?}");
        };
        assert_eq!((shaped.area, shaped.glow), (band, glow));
        assert_eq!(shaped.fill, Fill::Solid(Color::TRANSPARENT));
    }
    assert_eq!(
        ops[4..].to_vec(),
        focus_bands(window, 2)
            .map(|band| Op::Fill(Part::Edge, band, colour(1)))
            .to_vec()
    );
}

#[test]
fn a_painter_on_a_finer_grid_gets_the_variants_lengths_on_its_grid() {
    struct Fine(Recording);
    impl Painter for Fine {
        fn unit(&self) -> i32 {
            8
        }
        fn part(&mut self, part: Part) {
            self.0.part(part);
        }
        fn fill(&mut self, area: Area, color: Color) {
            self.0.fill(area, color);
        }
        fn shaped(&mut self, shaped: &Shaped) {
            self.0.shaped(shaped);
        }
        fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
            self.0.stroke(from, to, width, color);
        }
        fn text(&mut self, area: Area, text: &Text<'_>) {
            self.0.text(area, text);
        }
        fn image(&mut self, area: Area, image: &Image<'_>) {
            self.0.image(area, image);
        }
        fn icon(&mut self, area: Area, icon: Icon, color: Color) {
            self.0.icon(area, icon, color);
        }
    }
    let look = Look::new(Family::Shell).rest(colour(1));
    let mut fine = Fine(Recording::new());
    veil(
        &mut fine,
        &naming_one(Kind::Veil, SCANLINES),
        Area::new(0, 0, 80, 80),
        &look,
        State::REST,
    );
    let stripes = filled(&fine.0.ops[1..]);
    assert_eq!(
        stripes,
        vec![Area::new(0, 24, 80, 8), Area::new(0, 56, 80, 8)],
        "four pixels apart and one deep, on a grid of eight to the pixel"
    );
}

/// The theme's choice comes first, a surface's own house variant second
/// and standard last; a theme naming standard has chosen it, and a variant
/// this build does not carry is no choice at all.
#[test]
fn the_theme_chooses_before_a_house_variant_and_standard_comes_last() {
    let plain = Look::new(Family::Widgets);
    let house = plain.house(BEVELLED);
    let original = Theme::original();
    assert_eq!(Kind::Button.variant_for(&original, &plain), STANDARD);
    assert_eq!(
        Kind::Button.variant_for(&original, &house),
        BEVELLED,
        "under Original a window built out of bevels keeps its bevels"
    );
    let bevelled = naming_one(Kind::Button, BEVELLED);
    assert_eq!(
        Kind::Button.variant_for(&bevelled, &plain),
        BEVELLED,
        "a theme naming bevelled bevels every button"
    );
    let standard = naming_one(Kind::Button, STANDARD);
    assert_eq!(
        Kind::Button.variant_for(&standard, &house),
        STANDARD,
        "a theme naming standard draws standard over a house variant"
    );
    let unknown = naming_one(Kind::Button, "hologram");
    assert_eq!(
        Kind::Button.variant_for(&unknown, &house),
        BEVELLED,
        "a variant this build lacks leaves the house variant standing"
    );
    assert_eq!(Kind::Button.variant_for(&unknown, &plain), STANDARD);
    assert_eq!(
        Kind::Button.variant_for(&original, &plain.house("hologram")),
        STANDARD
    );
    assert_eq!(
        Kind::CheckBox.variant_for(&original, &house),
        STANDARD,
        "a kind without a bevelled painter draws standard"
    );
    assert_eq!(
        Kind::Field.variant_for(&bevelled, &house),
        BEVELLED,
        "naming one kind leaves the others to their house variant"
    );
}

/// Bevelled button: square face lit top/left; when held, bevel inverts and label shifts down-right
/// with the face (vs rounded outlined standard).
#[test]
fn a_bevelled_button_stands_out_on_its_bevel_and_turns_it_over_when_held() {
    let look = Look::new(Family::Widgets)
        .rest(colour(100))
        .pressed(colour(90))
        .edge(1, colour(70))
        .corners(Corners::all(Corner::Round(4.0)))
        .bevel(bevel(2.0));
    let box_area = Area::new(0, 0, 20, 10);
    let standard = recorded(|p| button(p, &Theme::original(), box_area, &look, State::REST));
    assert!(matches!(
        standard.as_slice(),
        [Op::Shaped(Part::Ground, shaped)] if shaped.edge == Some(Edge::new(1.0, colour(70)))
    ));

    let theme = naming_one(Kind::Button, BEVELLED);
    let bands = |first: Color, second: Color| {
        vec![
            Op::Fill(Part::Edge, Area::new(0, 8, 20, 2), second),
            Op::Fill(Part::Edge, Area::new(18, 0, 2, 10), second),
            Op::Fill(Part::Edge, Area::new(0, 0, 20, 2), first),
            Op::Fill(Part::Edge, Area::new(0, 0, 2, 10), first),
        ]
    };
    let mut raised = vec![Op::Fill(Part::Ground, box_area, colour(100))];
    raised.extend(bands(colour(200), colour(20)));
    assert_eq!(
        recorded(|p| button(
            p,
            &Theme::original(),
            box_area,
            &look.house(BEVELLED),
            State::REST
        )),
        raised,
        "the house bevel keeps its original bands"
    );
    let ring = |color| {
        Area::new(3, 3, 14, 4)
            .edges(1)
            .map(|r| Op::Fill(Part::Edge, r, color))
    };
    raised.extend(ring(colour(70)));
    assert_eq!(
        recorded(|p| button(p, &theme, box_area, &look, State::REST)),
        raised
    );
    let mut held = vec![Op::Fill(Part::Ground, box_area, colour(90))];
    held.extend(bands(colour(20), colour(200)));
    held.extend(ring(colour(70)));
    assert_eq!(
        recorded(|p| button(p, &theme, box_area, &look, State::REST.pressed(true))),
        held
    );
    let focused = recorded(|p| {
        button(
            p,
            &theme,
            box_area,
            &look.focus(8, colour(80)),
            State::REST.focused(true),
        )
    });
    assert_eq!(&focused[..5], &raised[..5]);
    assert_eq!(
        focused[5..],
        ring(colour(80)),
        "keep a visible face inside a thick ring"
    );
    let small = recorded(|p| button(p, &theme, Area::new(0, 0, 5, 5), &look, State::REST));
    assert_eq!(small.len(), 5, "no room for a separate outline");
    assert_eq!(
        button_inside(&theme, box_area, &look, State::REST.pressed(true)),
        Area::new(1, 1, 20, 10)
    );
    assert_eq!(
        button_inside(
            &Theme::original(),
            box_area,
            &look,
            State::REST.pressed(true)
        ),
        box_area,
        "a standard button keeps its label where it is"
    );
}

/// A bevelled field is sunk in, and a line runs round the inside of its
/// bevel only while the keys or the pointer are on it.
#[test]
fn a_bevelled_field_is_sunk_in_and_lined_while_it_is_attended_to() {
    let look = Look::new(Family::Widgets)
        .rest(colour(100))
        .edge(1, colour(70))
        .house(BEVELLED)
        .bevel(bevel(1.0));
    let box_area = Area::new(0, 0, 20, 10);
    let theme = Theme::original();
    let resting = recorded(|p| field(p, &theme, box_area, &look, State::REST));
    assert_eq!(resting.len(), 5, "a face and four bands: {resting:?}");
    assert_eq!(
        resting[3],
        Op::Fill(Part::Edge, Area::new(0, 0, 20, 1), colour(20)),
        "the shade runs along the top of a sunken field"
    );
    let focused = recorded(|p| field(p, &theme, box_area, &look, State::REST.focused(true)));
    assert_eq!(focused.len(), 9);
    assert!(focused[5..]
        .iter()
        .all(|op| matches!(op, Op::Fill(Part::Edge, _, c) if *c == colour(70))));
    let themed = naming_one(Kind::Field, BEVELLED);
    let wide = look.edge(2, colour(70));
    for (skin, state, width) in [
        (&theme, State::REST.focused(true), 1),
        (&themed, State::REST.hovered(true), 1),
        (&themed, State::REST.focused(true), 2),
    ] {
        let frame = recorded(|p| field(p, skin, box_area, &wide, state));
        assert_eq!(frame.len(), 9);
        for band in &frame[5..] {
            assert!(matches!(band, Op::Fill(Part::Edge, r, c)
                if *c == colour(70) && r.width.min(r.height) == width));
        }
    }
}

/// The applications' standard check box is a face carrying a tick, where
/// the shell's is an outline with a square inside it.
#[test]
fn an_application_s_check_box_carries_a_tick() {
    let look = Look::new(Family::Widgets)
        .rest(colour(30))
        .edge(1, colour(60))
        .mark(colour(90));
    let box_area = Area::new(0, 0, 16, 16);
    let theme = Theme::original();
    let ticked = recorded(|p| check_box(p, &theme, box_area, &look, State::REST.selected(true)));
    assert!(matches!(ticked[0], Op::Shaped(Part::Ground, _)));
    assert_eq!(
        ticked[1],
        Op::Icon(Part::Mark, Area::new(4, 4, 8, 8), Icon::Check, colour(90))
    );
    let clear = recorded(|p| check_box(p, &theme, box_area, &look, State::REST));
    assert_eq!(clear.len(), 1, "an unticked box is its face alone");
}

fn live_title_bar(theme: &Theme, family: Family, live: &TitleLive<'_>) -> Vec<Op> {
    let plate = Look::new(family).rest(colour(200)).edge(1, colour(120));
    let control = close_control(
        Area::new(370, 20, 30, 30),
        Look::new(family).rest(colour(200)).mark(colour(20)),
        State::REST,
    );
    recorded(|p| {
        title_bar_live(
            p,
            theme,
            Area::new(10, 20, 390, 30),
            &plate,
            &[control],
            true,
            live,
        )
    })
}

fn busy_window() -> TitleLive<'static> {
    TitleLive {
        focused: true,
        ink: Some(colour(20)),
        light: Some(Color::rgb(0, 200, 240)),
        code: Some(0x2a07),
        activity: &[0, 40, 255, 90, 200],
        scan: Some(0.5),
    }
}

/// Each title bar variant draws art of its own over the standard bar, in
/// the desktop's family; standard draws exactly what `title_bar` draws, so
/// Original's bars are unchanged by what a bar is told about its window.
#[test]
fn the_title_bar_variants_each_draw_something_of_their_own_over_the_standard_bar() {
    let standard = live_title_bar(&Theme::original(), Family::Shell, &busy_window());
    assert_eq!(
        standard,
        live_title_bar(&Theme::original(), Family::Shell, &TitleLive::NONE),
        "standard shows nothing of its window"
    );
    for variant in [READOUT, TAPE, WALNUT, KINTSUGI, SEIGAIHA, VITRAIL, WOVEN] {
        assert!(Kind::TitleBar.variants().contains(&variant));
        let chosen = naming_one(Kind::TitleBar, variant);
        assert_eq!(Kind::TitleBar.variant(&chosen), variant);
        let drawn = live_title_bar(&chosen, Family::Shell, &busy_window());
        assert_ne!(drawn, standard, "{variant} looks like standard");
        // Its art stands over the plate and under the button's mark.
        assert_eq!(drawn.first(), standard.first(), "{variant} keeps the plate");
        assert_eq!(
            drawn.last(),
            standard.last(),
            "{variant} keeps the mark last"
        );
        // None of its own art reaches under the button, but for lines along
        // the foot, which cross the whole strip as the standard line does.
        let art = drawn
            .iter()
            .filter(|op| !standard.contains(op) && !matches!(op, Op::Fill(Part::Edge, ..)))
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            filled(&art).iter().all(|area| area.right() <= 370),
            "{variant} draws under a button"
        );
    }
}

#[test]
fn a_wave_crest_leaves_narrow_titles_alone_and_stays_out_of_the_controls() {
    let theme = naming_one(Kind::TitleBar, SEIGAIHA);
    let look = Look::new(Family::Shell);
    assert_eq!(title_art_width(&theme, &look, 180), 0);
    let kept = title_art_width(&theme, &look, 390);
    let art = live_title_bar(&theme, Family::Shell, &busy_window());
    let mut disks = 0;
    for op in art {
        if let Op::Shaped(Part::State, shape) = op {
            assert!(rect_inside(shape.area, Area::new(370 - kept, 20, kept, 30)));
            disks += 1;
        }
    }
    assert!(disks > 1);
}

#[test]
fn lotus_buttons_and_messages_keep_two_opposite_round_corners() {
    let theme = naming(LOTUS);
    let look = Look::new(Family::Widgets)
        .rest(colour(20))
        .corners(Corners::all(Corner::Round(8.0)));
    for draw in [button, chat_bubble] {
        let ops = recorded(|p| draw(p, &theme, area(), &look, State::REST));
        let Op::Shaped(Part::Ground, shape) = &ops[0] else {
            panic!("missing face")
        };
        assert_eq!(shape.corners, look.corners.only([true, false, true, false]));
    }
}

/// A readout shows the window's code in the fixed-width face, a lamp, and
/// one bar of its trace for every sample the screen was busy in; a pass of
/// light crosses it only while one runs.
#[test]
fn a_readout_shows_the_window_s_code_lamp_trace_and_passing_light() {
    let theme = naming_one(Kind::TitleBar, READOUT);
    let drawn = live_title_bar(&theme, Family::Shell, &busy_window());
    assert!(drawn.iter().any(|op| matches!(
        op,
        Op::Text(Part::Label, _, text, _, FaceRole::Monospace) if text == "2A·07"
    )));
    let light = Color::rgb(0, 200, 240);
    let lit_bars = drawn
        .iter()
        .filter(|op| matches!(op, Op::Fill(Part::Mark, area, c) if *c == light && area.width == 2))
        .count();
    assert_eq!(lit_bars, 4, "one bar for every sample above nothing");
    let resting = live_title_bar(
        &theme,
        Family::Shell,
        &TitleLive {
            scan: None,
            ..busy_window()
        },
    );
    let strips = |ops: &[Op]| {
        ops.iter()
            .filter(|op| matches!(op, Op::Fill(Part::State, _, _)))
            .count()
    };
    assert!(strips(&drawn) > 0, "a pass of light is drawn while it runs");
    assert_eq!(strips(&resting), 0, "and nothing of it otherwise");
    assert!(
        drawn
            .iter()
            .all(|op| !matches!(op, Op::Shaped(Part::State, s) if !s.is_plain())),
        "the passing light is plain strips, never a gradient redrawn at every frame"
    );
    assert!(title_readout_width(&theme, &Look::new(Family::Shell)) > 0);
    for variant in [STANDARD, TAPE, WALNUT] {
        assert_eq!(
            title_readout_width(
                &naming_one(Kind::TitleBar, variant),
                &Look::new(Family::Shell)
            ),
            0,
            "{variant} keeps no room from the name"
        );
    }
    assert_eq!(
        title_readout_width(&theme, &Look::new(Family::Mutator)),
        0,
        "the Mutator's strips keep their room"
    );
}

/// The Mutator borrows the title bar's plate for panels that are no
/// window: whatever variant the theme names, they keep the standard bar.
#[test]
fn title_bar_art_is_the_desktop_s_alone() {
    for variant in [READOUT, TAPE, WALNUT, KINTSUGI, SEIGAIHA, VITRAIL, WOVEN] {
        let chosen = naming_one(Kind::TitleBar, variant);
        assert_eq!(
            live_title_bar(&chosen, Family::Mutator, &busy_window()),
            live_title_bar(&Theme::original(), Family::Mutator, &busy_window()),
            "{variant} reached a Mutator strip"
        );
    }
}

/// High contrast reads grain, tape, traces and corner sights as edges and
/// noise, so it draws the plain bar and buttons under every variant.
#[test]
fn high_contrast_draws_every_title_bar_variant_plain() {
    let _guard = AdoptedGuard::capture();
    crate::appearance::adopt(crate::appearance::Snapshot {
        preferences: crate::appearance::Preferences {
            high_contrast: true,
            ..crate::appearance::Preferences::default()
        },
        ..crate::appearance::Snapshot::default()
    });
    let standard = live_title_bar(&Theme::original(), Family::Shell, &busy_window());
    let hovered = close_control(
        Area::new(0, 0, 30, 30),
        Look::new(Family::Shell).rest(colour(1)).mark(colour(9)),
        State::REST.hovered(true),
    );
    for variant in [READOUT, TAPE, WALNUT, KINTSUGI, SEIGAIHA, VITRAIL, WOVEN] {
        let chosen = naming(variant);
        assert_eq!(
            live_title_bar(&chosen, Family::Shell, &busy_window()),
            standard,
            "{variant} under high contrast"
        );
        assert_eq!(
            recorded(|p| title_button(p, &chosen, &hovered)),
            recorded(|p| title_button(p, &Theme::original(), &hovered))
        );
        assert_eq!(title_readout_width(&chosen, &Look::new(Family::Shell)), 0);
    }
}

/// A readout's title button marks the button the pointer is on with corner
/// brackets in its mark colour, and a resting one as standard does.
#[test]
fn a_readout_title_button_trains_a_sight_on_the_button_under_the_pointer() {
    let theme = naming_one(Kind::TitleButton, READOUT);
    let resting = close_control(
        Area::new(0, 0, 30, 30),
        Look::new(Family::Shell)
            .rest(colour(1))
            .hover(colour(2))
            .mark(colour(9)),
        State::REST,
    );
    assert_eq!(
        recorded(|p| title_button(p, &theme, &resting)),
        recorded(|p| title_button(p, &Theme::original(), &resting))
    );
    let hovered = TitleControl {
        state: State::REST.hovered(true),
        ..resting
    };
    let drawn = recorded(|p| title_button(p, &theme, &hovered));
    let sights = drawn
        .iter()
        .filter(|op| matches!(op, Op::Fill(Part::Edge, _, c) if *c == colour(9)))
        .count();
    assert_eq!(sights, 8, "four corners of two arms each");
}

#[test]
fn kintsugi_title_bar_and_button_draw_distinct_lacquer_gold_art() {
    let theme = naming(KINTSUGI);
    let standard = live_title_bar(&Theme::original(), Family::Shell, &busy_window());
    let focused = live_title_bar(&theme, Family::Shell, &busy_window());
    let unfocused = live_title_bar(
        &theme,
        Family::Shell,
        &TitleLive {
            focused: false,
            ..busy_window()
        },
    );
    assert_ne!(focused, standard);
    assert_ne!(unfocused, standard);
    assert_ne!(focused, unfocused);
    assert_eq!(title_readout_width(&theme, &Look::new(Family::Shell)), 0);

    let button_theme = naming_one(Kind::TitleButton, KINTSUGI);
    let resting = close_control(
        Area::new(0, 0, 30, 30),
        Look::new(Family::Shell)
            .rest(colour(1))
            .hover(colour(2))
            .mark(colour(9)),
        State::REST,
    );
    assert_eq!(
        recorded(|p| title_button(p, &button_theme, &resting)),
        recorded(|p| title_button(p, &Theme::original(), &resting))
    );
    let hovered = TitleControl {
        state: State::REST.hovered(true),
        ..resting
    };
    let drawn = recorded(|p| title_button(p, &button_theme, &hovered));
    let hairlines = drawn
        .iter()
        .filter(|op| matches!(op, Op::Fill(Part::Edge, _, c) if *c == colour(9)))
        .count();
    assert_eq!(hairlines, 2, "top and bottom gold inlay hairlines");
}

#[test]
fn vitrail_cross_surface_skins_draw_distinct_leaded_glass_art() {
    let theme = naming(VITRAIL);
    let original = Theme::original();
    let look = Look::new(Family::Shell)
        .rest(colour(30))
        .hover(colour(45))
        .pressed(colour(55))
        .selected(colour(60))
        .edge(1, colour(90))
        .mark(colour(180))
        .corners(Corners::all(Corner::Cut(4.0)));
    let state = State::REST.hovered(true).selected(true);

    let standard_title = live_title_bar(&original, Family::Shell, &busy_window());
    let focused_title = live_title_bar(&theme, Family::Shell, &busy_window());
    let unfocused_title = live_title_bar(
        &theme,
        Family::Shell,
        &TitleLive {
            focused: false,
            ..busy_window()
        },
    );
    assert_ne!(focused_title, standard_title);
    assert_ne!(unfocused_title, standard_title);
    assert_ne!(focused_title, unfocused_title);
    assert_eq!(title_readout_width(&theme, &Look::new(Family::Shell)), 0);

    let hovered_btn = close_control(
        Area::new(0, 0, 30, 30),
        Look::new(Family::Shell)
            .rest(colour(1))
            .hover(colour(2))
            .mark(colour(9)),
        State::REST.hovered(true),
    );
    assert_ne!(
        recorded(|p| title_button(p, &theme, &hovered_btn)),
        recorded(|p| title_button(p, &original, &hovered_btn))
    );

    let bar_area = Area::new(0, 0, 640, 36);
    assert_ne!(
        recorded(|p| bar(p, &theme, bar_area, &look)),
        recorded(|p| bar(p, &original, bar_area, &look))
    );
    assert_ne!(
        recorded(|p| bar_button(p, &theme, area(), &look, state)),
        recorded(|p| bar_button(p, &original, area(), &look, state))
    );
    assert_ne!(
        recorded(|p| button(p, &theme, area(), &look, state)),
        recorded(|p| button(p, &original, area(), &look, state))
    );
    assert_ne!(
        recorded(|p| tab(p, &theme, area(), &look, state)),
        recorded(|p| tab(p, &original, area(), &look, state))
    );
    assert_ne!(
        recorded(|p| progress(p, &theme, area(), 60, &look)),
        recorded(|p| progress(p, &original, area(), 60, &look))
    );
    assert_ne!(
        recorded(|p| menu_panel(p, &theme, area(), &look)),
        recorded(|p| menu_panel(p, &original, area(), &look))
    );
    assert_ne!(
        recorded(|p| dialog(p, &theme, area(), &look)),
        recorded(|p| dialog(p, &original, area(), &look))
    );
    assert_ne!(
        recorded(|p| card(p, &theme, area(), &look, state)),
        recorded(|p| card(p, &original, area(), &look, state))
    );
    assert_ne!(
        recorded(|p| notification(p, &theme, area(), &look, state, true)),
        recorded(|p| notification(p, &original, area(), &look, state, true))
    );
    assert_ne!(
        recorded(|p| focus_border(p, &theme, Area::new(10, 10, 200, 120), 2, &look)),
        recorded(|p| focus_border(p, &original, Area::new(10, 10, 200, 120), 2, &look))
    );
    assert_ne!(
        recorded(|p| focus_border(p, &theme, Area::new(10, 10, 200, 120), 2, &look)),
        recorded(|p| focus_border(
            p,
            &naming_one(Kind::FocusBorder, BRACKETS),
            Area::new(10, 10, 200, 120),
            2,
            &look
        ))
    );
    let curtain_ops = recorded(|p| curtain(p, &theme, Area::new(0, 0, 240, 160), &look));
    assert_eq!(
        curtain_ops.first(),
        Some(&Op::Fill(
            Part::Ground,
            Area::new(0, 0, 240, 160),
            colour(30)
        )),
        "vitrail curtain still lays down a complete opaque sheet first"
    );
    assert_ne!(
        curtain_ops,
        recorded(|p| curtain(p, &original, Area::new(0, 0, 240, 160), &look))
    );
    let widget_look = Look::new(Family::Widgets)
        .rest(colour(30))
        .hover(colour(45))
        .pressed(colour(55))
        .selected(colour(60))
        .edge(1, colour(90))
        .mark(colour(180))
        .corners(Corners::all(Corner::Scoop(6.0)));
    let track = Area::new(10, 20, 120, 10);
    let thumb = Area::new(40, 14, 22, 22);
    let switch_box = Area::new(10, 20, 48, 24);
    let check_box_area = Area::new(10, 20, 20, 20);
    let scroll_track = Area::new(0, 0, 12, 120);
    let scroll_thumb = Area::new(1, 20, 10, 40);
    let focused = State::REST.selected(true).hovered(true).focused(true);
    assert_ne!(
        recorded(|p| field(p, &theme, area(), &widget_look, focused)),
        recorded(|p| field(p, &original, area(), &widget_look, focused))
    );
    assert_ne!(
        recorded(|p| check_box(p, &theme, check_box_area, &widget_look, focused)),
        recorded(|p| check_box(p, &original, check_box_area, &widget_look, focused))
    );
    assert_ne!(
        recorded(|p| switch(p, &theme, switch_box, &widget_look, focused)),
        recorded(|p| switch(p, &original, switch_box, &widget_look, focused))
    );
    assert_ne!(
        recorded(|p| slider(p, &theme, track, 60, thumb, &widget_look, focused)),
        recorded(|p| slider(p, &original, track, 60, thumb, &widget_look, focused))
    );
    assert_ne!(
        recorded(|p| scrollbar(p, &theme, scroll_track, scroll_thumb, &widget_look, focused)),
        recorded(|p| scrollbar(
            p,
            &original,
            scroll_track,
            scroll_thumb,
            &widget_look,
            focused
        ))
    );
    assert_ne!(
        recorded(|p| menu_item(p, &theme, area(), &look, focused)),
        recorded(|p| menu_item(p, &original, area(), &look, focused))
    );
    assert_ne!(
        recorded(|p| tooltip(p, &theme, area(), &look)),
        recorded(|p| tooltip(p, &original, area(), &look))
    );
    assert_ne!(
        recorded(|p| popup(p, &theme, area(), &look)),
        recorded(|p| popup(p, &original, area(), &look))
    );
    assert_ne!(
        recorded(|p| lock_field(p, &theme, area(), &look, focused)),
        recorded(|p| lock_field(p, &original, area(), &look, focused))
    );
    assert_ne!(
        recorded(|p| chat_bubble(p, &theme, area(), &look, focused)),
        recorded(|p| chat_bubble(p, &original, area(), &look, focused))
    );

    let _guard = AdoptedGuard::capture();
    crate::appearance::adopt(crate::appearance::Snapshot {
        preferences: crate::appearance::Preferences {
            high_contrast: true,
            ..crate::appearance::Preferences::default()
        },
        ..crate::appearance::Snapshot::default()
    });
    assert_eq!(
        recorded(|p| bar(p, &theme, bar_area, &look)),
        recorded(|p| bar(p, &original, bar_area, &look))
    );
    assert_eq!(
        recorded(|p| button(p, &theme, area(), &look, state)),
        recorded(|p| button(p, &original, area(), &look, state))
    );
    assert_eq!(
        recorded(|p| tab(p, &theme, area(), &look, state)),
        recorded(|p| tab(p, &original, area(), &look, state))
    );
    assert_eq!(
        recorded(|p| curtain(p, &theme, Area::new(0, 0, 240, 160), &look)),
        recorded(|p| curtain(p, &original, Area::new(0, 0, 240, 160), &look))
    );
    assert_eq!(
        recorded(|p| field(p, &theme, area(), &widget_look, focused)),
        recorded(|p| field(p, &original, area(), &widget_look, focused))
    );
    assert_eq!(
        recorded(|p| check_box(p, &theme, check_box_area, &widget_look, focused)),
        recorded(|p| check_box(p, &original, check_box_area, &widget_look, focused))
    );
    assert_eq!(
        recorded(|p| switch(p, &theme, switch_box, &widget_look, focused)),
        recorded(|p| switch(p, &original, switch_box, &widget_look, focused))
    );
    assert_eq!(
        recorded(|p| slider(p, &theme, track, 60, thumb, &widget_look, focused)),
        recorded(|p| slider(p, &original, track, 60, thumb, &widget_look, focused))
    );
    assert_eq!(
        recorded(|p| scrollbar(p, &theme, scroll_track, scroll_thumb, &widget_look, focused)),
        recorded(|p| scrollbar(
            p,
            &original,
            scroll_track,
            scroll_thumb,
            &widget_look,
            focused
        ))
    );
    assert_eq!(
        recorded(|p| menu_item(p, &theme, area(), &look, focused)),
        recorded(|p| menu_item(p, &original, area(), &look, focused))
    );
    assert_eq!(
        recorded(|p| tooltip(p, &theme, area(), &look)),
        recorded(|p| tooltip(p, &original, area(), &look))
    );
    assert_eq!(
        recorded(|p| popup(p, &theme, area(), &look)),
        recorded(|p| popup(p, &original, area(), &look))
    );
    assert_eq!(
        recorded(|p| lock_field(p, &theme, area(), &look, focused)),
        recorded(|p| lock_field(p, &original, area(), &look, focused))
    );
    assert_eq!(
        recorded(|p| chat_bubble(p, &theme, area(), &look, focused)),
        recorded(|p| chat_bubble(p, &original, area(), &look, focused))
    );
}

#[test]
fn the_waves_keep_the_opaque_curtain_and_stay_on_their_display() {
    let _guard = AdoptedGuard::capture();
    let theme = naming_one(Kind::Curtain, SEIGAIHA);
    let look = Look::new(Family::Shell).rest(colour(1)).mark(colour(3));
    let screen = Area::new(-1080, 333, 1080, 1920);
    let draw = || recorded(|p| curtain(p, &theme, screen, &look));
    let ops = draw();
    assert_eq!(ops[0], Op::Fill(Part::Ground, screen, colour(1)));
    assert!(ops.len() > 1);
    for op in &ops[1..] {
        let area = match op {
            Op::Fill(Part::Mark, area, _) => *area,
            Op::Shaped(Part::Mark, shape) => shape.area,
            _ => panic!("{op:?}"),
        };
        assert!(rect_inside(area, screen));
    }
    let mut snapshot = crate::appearance::Snapshot::default();
    snapshot.preferences.high_contrast = true;
    crate::appearance::adopt(snapshot);
    assert_eq!(draw(), ops[..1]);
}

#[test]
fn woven_seams_stay_inside_the_face_and_leave_protected_kinds_plain() {
    let _guard = AdoptedGuard::capture();
    let woven = naming(WOVEN);
    let standard = every_kind(&Theme::original());
    let stitched = every_kind(&woven);
    for (i, (a, b)) in standard.iter().zip(stitched).enumerate() {
        if [0, 1, 7, 10, 15, 16, 19, 20, 21, 22].contains(&i) {
            assert_ne!(*a, b, "missing seam on drawing {i}");
            assert!(b
                .iter()
                .filter_map(|op| match op {
                    Op::Fill(Part::Edge, rect, _) => Some(rect),
                    _ => None,
                })
                .all(|rect| rect_inside(*rect, area())));
        } else {
            assert_eq!(*a, b, "unexpected change on drawing {i}");
        }
    }
    let mut snapshot = crate::appearance::current();
    snapshot.preferences.high_contrast = true;
    crate::appearance::adopt(snapshot);
    assert_eq!(every_kind(&woven), every_kind(&Theme::original()));
}
