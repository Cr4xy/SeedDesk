//! What the skins draw, written down by a painter that only records.

use super::super::theme::{CornerStyle, Shadow, Shape, Theme};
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

pub(crate) fn every_kind(theme: &Theme) -> Vec<Vec<Op>> {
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

/// A surface's own house variant draws where this build carries it for the
/// kind, and standard everywhere else.
#[test]
fn a_house_variant_draws_where_its_kind_carries_it_and_standard_elsewhere() {
    let plain = Look::new(Family::Widgets);
    let house = plain.house(BEVELLED);
    let original = Theme::original();
    assert_eq!(Kind::Button.variant_for(&original, &plain), STANDARD);
    assert_eq!(
        Kind::Button.variant_for(&original, &house),
        BEVELLED,
        "under Original a window built out of bevels keeps its bevels"
    );
    assert_eq!(Kind::Button.variant(&original), STANDARD);
    assert_eq!(
        Kind::Button.variant_for(&original, &plain.house("hologram")),
        STANDARD,
        "a variant this build lacks draws standard"
    );
    assert_eq!(
        Kind::CheckBox.variant_for(&original, &house),
        STANDARD,
        "a kind without a bevelled painter draws standard"
    );
    assert_eq!(Kind::Field.variant_for(&original, &house), BEVELLED);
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
    let theme = Theme::original();
    let standard = recorded(|p| button(p, &theme, box_area, &look, State::REST));
    assert!(matches!(
        standard.as_slice(),
        [Op::Shaped(Part::Ground, shaped)] if shaped.edge == Some(Edge::new(1.0, colour(70)))
    ));

    let house = look.house(BEVELLED);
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
        recorded(|p| button(p, &theme, box_area, &house, State::REST)),
        raised,
        "the house bevel keeps its original bands"
    );
    let mut held = vec![Op::Fill(Part::Ground, box_area, colour(90))];
    held.extend(bands(colour(20), colour(200)));
    assert_eq!(
        recorded(|p| button(p, &theme, box_area, &house, State::REST.pressed(true))),
        held
    );
    assert_eq!(
        button_inside(&theme, box_area, &house, State::REST.pressed(true)),
        Area::new(1, 1, 20, 10)
    );
    assert_eq!(
        button_inside(&theme, box_area, &look, State::REST.pressed(true)),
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
    let wide = look.edge(2, colour(70));
    for state in [State::REST.focused(true), State::REST.hovered(true)] {
        for edged in [&look, &wide] {
            let frame = recorded(|p| field(p, &theme, box_area, edged, state));
            assert_eq!(frame.len(), 9);
            for band in &frame[5..] {
                assert!(matches!(band, Op::Fill(Part::Edge, r, c)
                    if *c == colour(70) && r.width.min(r.height) == 1));
            }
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

/// The standard title bar draws exactly what `title_bar` draws, so Original's
/// bars are unchanged by what a bar is told about its window.
#[test]
fn the_standard_title_bar_shows_nothing_of_its_window() {
    let standard = live_title_bar(&Theme::original(), Family::Shell, &busy_window());
    assert_eq!(
        standard,
        live_title_bar(&Theme::original(), Family::Shell, &TitleLive::NONE),
        "standard shows nothing of its window"
    );
}
