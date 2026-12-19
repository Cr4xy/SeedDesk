//! Canvas/theme rendering for seeddesk_app_ui::combobox. Callers share list() across painting, hit
//! testing, and Point at... so all three agree on popup geometry.

use seeddesk_ui::appearance::skin::{self, State};

use crate::canvas::Canvas;
use crate::controls::{self, FieldStyle};
use crate::geom::Rect;
use crate::keys::Key;
use crate::looks;
use crate::scrollbar::{self, Scrollbar};
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

pub use seeddesk_app_ui::combobox::{Combobox, List, ListStyle, Response};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub enabled: bool,
    pub hovered: bool,
    pub pressed: bool,
    pub open: bool,
    pub focused: bool,
}

impl Look {
    pub const IDLE: Self = Self {
        enabled: true,
        hovered: false,
        pressed: false,
        open: false,
        focused: false,
    };
}

/// How tall one option's row stands: a menu row's height, because an open
/// list is a menu of the options.
fn row_height() -> i32 {
    seeddesk_ui::appearance::metric(30)
}

const MAX_ROWS: usize = 8;
/// The frame between the list's edge and its rows, which is also where a
/// long list's scroll thumb runs.
const INSET: i32 = 4;
const GAP: i32 = 2;

/// Returns list layout metrics for a field of width; the popup list is never narrower than its
/// field.
#[must_use]
pub fn list_style(width: i32) -> ListStyle {
    ListStyle {
        row_height: row_height(),
        inset: INSET,
        max_rows: MAX_ROWS,
        width,
        gap: GAP,
    }
}

#[must_use]
pub fn list(combobox: &Combobox, field: Rect, count: usize, within: Rect) -> List {
    combobox.list(field.into(), count, &list_style(field.width), within.into())
}

/// The row one option of an open list is drawn in, or nothing when it is
/// scrolled out of sight.
#[must_use]
pub fn option(list: &List, index: usize) -> Option<Rect> {
    list.option(index).map(Rect::from)
}

#[must_use]
pub fn key(key: Key, typed: Option<&str>) -> Option<seeddesk_app_ui::combobox::Key> {
    use seeddesk_app_ui::combobox::Key as ListKey;
    Some(match key {
        Key::Up => ListKey::Up,
        Key::Down => ListKey::Down,
        Key::PageUp => ListKey::PageUp,
        Key::PageDown => ListKey::PageDown,
        Key::Home => ListKey::Home,
        Key::End => ListKey::End,
        Key::Enter => ListKey::Choose,
        Key::Character if typed == Some(" ") => ListKey::Choose,
        Key::Escape => ListKey::Close,
        _ => return None,
    })
}

pub const FIELD_DRAW: WidgetSource = widget_source!(Draw);

/// Draws the closed combobox using controls::field_frame (focused border when focused or open,
/// disabled look when !enabled); apps with custom text-field styles pass their FieldStyle here to
/// match.
pub fn field(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    chosen: &str,
    look: Look,
    style: &FieldStyle,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    if look.enabled {
        controls::field_frame(
            canvas,
            area,
            style,
            look.focused || look.open,
            look.hovered || look.pressed,
            1.0,
        );
    } else {
        controls::disabled_field_frame(canvas, area, style);
    }
    let (words, mark) = area.split_right(area.height.min(area.width / 2));
    text.draw_in(
        canvas,
        controls::field_text_area(words),
        Align::Left,
        chosen,
        style.size,
        if look.enabled { style.ink } else { style.hint },
    );
    text.draw_in(
        canvas,
        mark,
        Align::Centre,
        crate::icon_labels::ICON_DESCENDING,
        style.size,
        if look.enabled {
            style.hint
        } else {
            theme::role_text_disabled()
        },
    );
}

pub const LIST_DRAW: WidgetSource = widget_source!(Draw);

/// Draws the open popup list over window content: highlighted row uses selection colour, currently
/// chosen option gets a checkmark, and overflowing lists show a scroll thumb in the inset.
pub fn options<'a>(
    canvas: &mut Canvas,
    text: &Text,
    list: &List,
    label: impl Fn(usize) -> Option<&'a str>,
    highlighted: usize,
    chosen: usize,
) {
    let _control = crate::shown_text::control();
    let frame = Rect::from(list.frame);
    if frame.is_empty() {
        return;
    }
    let plate = looks::widget()
        .rest(looks::colour(theme::role_dialog()))
        .edge(1, looks::colour(theme::role_dialog_edge()))
        .corners(looks::rounded(theme::role_radius()));
    let lit = looks::widget()
        .hover(looks::colour(theme::row_selected()))
        .corners(looks::rounded(theme::role_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::menu_panel(canvas, theme, looks::area(frame), &plate);
    });
    for (index, row) in list.shown() {
        let row = Rect::from(row);
        if index == highlighted {
            looks::paint(canvas, 1.0, |canvas, theme| {
                skin::menu_item(
                    canvas,
                    theme,
                    looks::area(row),
                    &lit,
                    State::REST.hovered(true),
                );
            });
        }
        let (words, mark) = row.split_right(row.height.min(row.width / 2));
        text.draw_in(
            canvas,
            words.inset_xy(theme::role_padding(), 0),
            Align::Left,
            label(index).unwrap_or_default(),
            theme::text_size(),
            theme::role_text(),
        );
        if index == chosen {
            canvas.tick(mark.inset(mark.height / 4), theme::role_text_strong());
        }
    }
    if list.scrolls() {
        let track = Rect::new(
            frame.right() - INSET,
            frame.y + INSET,
            INSET - 1,
            frame.height - INSET * 2,
        );
        Scrollbar::vertical(
            track,
            i64::try_from(list.count()).unwrap_or(i64::MAX),
            i64::try_from(list.rows).unwrap_or(0),
            i64::try_from(list.first).unwrap_or(0),
        )
        .paint(
            canvas,
            scrollbar::Look {
                track: None,
                ..scrollbar::Look::standard()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{field, key, list, option, options, Combobox, FieldStyle, Look};
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::text::Text;
    use crate::theme;
    use seeddesk_app_ui::combobox::Key as ListKey;

    const BACKGROUND: u32 = 0xff00_0000;
    const WINDOW: Rect = Rect::new(0, 0, 360, 320);

    fn painted(draw: impl FnOnce(&mut Canvas, &Text)) -> impl Fn(i32, i32) -> u32 {
        let frame = crate::test_harness::TestFrame::paint_text(
            WINDOW.width,
            WINDOW.height,
            Some(BACKGROUND),
            draw,
        )
        .keep();
        move |x, y| frame.pixel(x, y)
    }

    #[test]
    fn a_list_takes_the_keys_a_menu_takes_and_no_others() {
        for (pressed, typed, meant) in [
            (Key::Up, None, ListKey::Up),
            (Key::Down, None, ListKey::Down),
            (Key::PageUp, None, ListKey::PageUp),
            (Key::PageDown, None, ListKey::PageDown),
            (Key::Home, None, ListKey::Home),
            (Key::End, None, ListKey::End),
            (Key::Enter, None, ListKey::Choose),
            (Key::Character, Some(" "), ListKey::Choose),
            (Key::Escape, None, ListKey::Close),
        ] {
            assert_eq!(key(pressed, typed), Some(meant), "{pressed:?}");
        }
        assert_eq!(
            key(Key::Tab, None),
            None,
            "Tab leaves the list to the window"
        );
        assert_eq!(key(Key::Left, None), None);
        assert_eq!(
            key(Key::Character, Some("a")),
            None,
            "a letter is no choice"
        );
    }

    #[test]
    fn keysyms_from_either_block_mean_the_same_to_a_list() {
        use smithay_client_toolkit::seat::keyboard::Keysym;
        let read = |keysym: Keysym, typed: Option<&str>| {
            let (pressed, typed) = crate::keys::pressed(
                keysym.raw(),
                typed,
                crate::keys::modifiers(Default::default()),
            )?;
            key(pressed, typed.as_deref())
        };
        for (main, keypad, meant) in [
            (Keysym::Up, Keysym::KP_Up, ListKey::Up),
            (Keysym::Down, Keysym::KP_Down, ListKey::Down),
            (Keysym::Page_Up, Keysym::KP_Page_Up, ListKey::PageUp),
            (Keysym::Page_Down, Keysym::KP_Page_Down, ListKey::PageDown),
            (Keysym::Home, Keysym::KP_Home, ListKey::Home),
            (Keysym::End, Keysym::KP_End, ListKey::End),
            (Keysym::Return, Keysym::KP_Enter, ListKey::Choose),
        ] {
            assert_eq!(read(main, None), Some(meant), "{main:?}");
            assert_eq!(read(keypad, None), Some(meant), "{keypad:?}");
        }
        assert_eq!(read(Keysym::space, Some(" ")), Some(ListKey::Choose));
        assert_eq!(read(Keysym::KP_Space, Some(" ")), Some(ListKey::Choose));
        assert_eq!(read(Keysym::Escape, None), Some(ListKey::Close));
        assert_eq!(
            read(Keysym::a, Some("a")),
            None,
            "a letter is nothing to a list"
        );
        assert_eq!(read(Keysym::Left, None), None, "nor is Left");
    }

    #[test]
    fn a_list_opens_from_its_field_inside_the_window_one_menu_row_per_option() {
        let near_the_foot = Rect::new(20, 280, 140, 30);
        let mut combobox = Combobox::new();
        combobox.open(1, 3, 8);
        let open = list(&combobox, near_the_foot, 3, WINDOW);
        assert!(
            open.above,
            "there is no room below a field at the window's foot"
        );
        let frame = Rect::from(open.frame);
        assert!(frame.bottom() <= near_the_foot.y, "{frame:?}");
        assert!(
            frame.width >= near_the_foot.width,
            "never narrower than its field"
        );
        assert!(frame.y >= WINDOW.y && frame.right() <= WINDOW.right());
        let rows = (0..3)
            .map(|index| option(&open, index).expect("every option has a row"))
            .collect::<Vec<_>>();
        assert!(rows.windows(2).all(|pair| pair[0].bottom() == pair[1].y));
        assert!(rows.iter().all(|row| row.height == rows[0].height));
        assert_eq!(option(&open, 3), None, "there is no fourth option");
    }

    #[test]
    fn a_closed_field_says_what_is_chosen_and_wears_a_field_face() {
        let area = Rect::new(20, 20, 160, 30);
        let idle = painted(|canvas, text| {
            field(
                canvas,
                text,
                area,
                "Unicode",
                Look::IDLE,
                &FieldStyle::standard(),
            )
        });
        assert_eq!(idle(area.x + 3, area.centre_y()), theme::role_field());
        assert_eq!(idle(area.centre_x(), area.y), theme::role_field_edge());
        let written = (area.x + 4..area.centre_x())
            .any(|x| (area.y + 4..area.bottom() - 4).any(|y| idle(x, y) != theme::role_field()));
        assert!(written, "the chosen option is written in the field");

        let focused = painted(|canvas, text| {
            field(
                canvas,
                text,
                area,
                "Unicode",
                Look {
                    focused: true,
                    ..Look::IDLE
                },
                &FieldStyle::standard(),
            );
        });
        assert_eq!(
            focused(area.centre_x(), area.y),
            theme::field_edge_focused(),
            "the keyboard being on it shows on its edge"
        );

        let disabled = painted(|canvas, text| {
            field(
                canvas,
                text,
                area,
                "Unicode",
                Look {
                    enabled: false,
                    ..Look::IDLE
                },
                &FieldStyle::standard(),
            );
        });
        assert_eq!(
            disabled(area.x + 3, area.centre_y()),
            theme::role_button_disabled()
        );
    }

    #[test]
    fn an_open_list_highlights_one_option_and_ticks_the_chosen_one() {
        let field_area = Rect::new(20, 20, 160, 30);
        let mut combobox = Combobox::new();
        combobox.open(0, 3, 8);
        assert!(combobox.highlight(2, 3));
        let open = list(&combobox, field_area, 3, WINDOW);
        let labels = ["Unicode", "Latin-1", "Shift JIS"];
        let pixel = painted(|canvas, text| {
            options(
                canvas,
                text,
                &open,
                |index| labels.get(index).copied(),
                combobox.highlighted(),
                0,
            );
        });
        let frame = Rect::from(open.frame);
        assert_eq!(pixel(frame.centre_x(), frame.y), theme::role_dialog_edge());
        let first = option(&open, 0).expect("a first row");
        let third = option(&open, 2).expect("a third row");
        assert_eq!(pixel(third.x + 2, third.centre_y()), theme::row_selected());
        assert_eq!(pixel(first.x + 2, first.centre_y()), theme::role_dialog());
        let ticked = |row: Rect| {
            (row.right() - row.height..row.right())
                .any(|x| (row.y..row.bottom()).any(|y| pixel(x, y) != theme::role_dialog()))
        };
        assert!(ticked(first), "the chosen option carries its tick");
        let second = option(&open, 1).expect("a second row");
        assert!(!ticked(second), "an option that is not chosen has none");
    }

    #[test]
    fn a_list_longer_than_its_room_shows_how_far_down_it_is() {
        let field_area = Rect::new(20, 20, 160, 30);
        let labels = (0..20)
            .map(|index| format!("Option {index}"))
            .collect::<Vec<_>>();
        let mut combobox = Combobox::new();
        combobox.open(0, labels.len(), 8);
        let open = list(&combobox, field_area, labels.len(), WINDOW);
        assert!(open.scrolls());
        let pixel = painted(|canvas, text| {
            options(
                canvas,
                text,
                &open,
                |index| labels.get(index).map(String::as_str),
                0,
                0,
            );
        });
        let frame = Rect::from(open.frame);
        let thumb = (frame.y + 4..frame.bottom() - 4)
            .any(|y| pixel(frame.right() - 3, y) == theme::role_scroll_thumb());
        assert!(thumb, "the thumb runs in the list's frame");
    }
}
