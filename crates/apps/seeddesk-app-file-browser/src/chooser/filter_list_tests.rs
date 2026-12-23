//! The chooser's list of file kinds, the places Tab stops at, and what the panel says about its
//! own controls.

use super::{Chooser, Item, Outcome, Place, Purpose, Target};
use crate::canvas::Canvas;
use crate::combobox;
use crate::files::{self, Kind};
use crate::geom::Rect;
use crate::keys::Key;
use crate::scroll_view::Wheel;
use crate::test_helpers::{control_node, entry_of, raw_app};
use seeddesk_app_ui::inventory::{Node, Value};
use seeddesk_ui::TextFieldModifiers;
use std::path::PathBuf;

const WINDOW: Rect = Rect::new(0, 0, 1000, 720);
const FOLDER: &str = "/filter-list-fixture";

/// A panel over a folder no worker, disk or clock takes part in.
#[track_caller]
fn chooser(purpose: Purpose, filters: usize) -> Chooser {
    let folder = PathBuf::from(FOLDER);
    let mut app = raw_app(&folder, &folder);
    let request = app.listing_identity().unwrap();
    let entries = ["holiday.f00", "notes.f01", "song.f02"]
        .map(|name| entry_of(folder.join(name), Kind::File, 12))
        .to_vec();
    app.directory_listed(request, folder, Ok(entries));
    let mut chooser = Chooser::in_window(app, purpose);
    chooser.fill_the_window();
    chooser.offer(
        (0..filters)
            .map(|at| files::Filter::named(format!("Kind {at}"), [format!("f{at:02}")]))
            .collect(),
    );
    chooser.lay_out(WINDOW);
    chooser
}

fn at(chooser: &mut Chooser, area: Rect) {
    chooser.pointer_moved(Some((area.centre_x(), area.centre_y())));
}

fn click(chooser: &mut Chooser, area: Rect) -> Outcome {
    at(chooser, area);
    chooser.press();
    chooser.release(1)
}

fn tab(chooser: &mut Chooser, backwards: bool) {
    let modifiers = TextFieldModifiers {
        shift: backwards,
        ..TextFieldModifiers::default()
    };
    assert_eq!(chooser.key(Key::Tab, modifiers, None), Outcome::Nothing);
}

fn space(chooser: &mut Chooser) -> Outcome {
    chooser.press_char(TextFieldModifiers::default(), " ")
}

fn open_row(chooser: &Chooser, index: usize) -> Rect {
    let list = chooser.layout().filter_options.expect("an open list");
    combobox::option(&list, index).expect("a row in sight")
}

#[track_caller]
fn labelled<'a>(
    inventory: &'a seeddesk_app_ui::inventory::Inventory,
    role: &str,
    label: &str,
) -> &'a Node {
    inventory
        .nodes
        .iter()
        .find(|node| node.role == role && node.label == label)
        .unwrap_or_else(|| panic!("no {role} {label:?} in {:#?}", inventory.nodes))
}

fn painted(chooser: &Chooser) -> impl Fn(i32, i32) -> u32 {
    let (width, height) = (WINDOW.width, WINDOW.height);
    let mut bytes = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
    let mut canvas = Canvas::new(&mut bytes, width, height, 1);
    super::paint::frame(&mut canvas, chooser);
    let pixels = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| canvas.pixel(x, y))
        .collect::<Vec<_>>();
    crate::frame_png::keep(&bytes, width, height, 1);
    move |x, y| pixels[usize::try_from(y * width + x).unwrap()]
}

#[test]
fn a_few_readable_kinds_are_buttons_and_more_are_a_list() {
    for (count, buttons) in [(1, 0), (2, 2), (3, 3), (4, 0), (15, 0)] {
        let chooser = chooser(Purpose::Open, count);
        let layout = chooser.layout();
        assert_eq!(layout.filters.len(), buttons, "{count}");
        assert_eq!(layout.filter_box.is_empty(), count <= 3, "{count}");
        assert!(layout.filter_box.right() <= layout.cancel.x, "{count}");
    }
    // Three names that would not be readable beside each other.
    let mut squeezed = chooser(Purpose::Open, 1);
    squeezed.offer(
        ["Portable pictures", "Photographs", "Moving pictures"]
            .map(|label| files::Filter::named(label, ["png"]))
            .to_vec(),
    );
    assert_eq!(squeezed.lay_out(WINDOW).filters.len(), 3);
    let narrow = squeezed.lay_out(Rect::new(0, 0, 480, 360)).clone();
    assert!(narrow.filters.is_empty());
    assert!(!narrow.filter_box.is_empty());
    assert!(narrow.filter_box.right() <= narrow.cancel.x);
}

#[test]
fn the_pointer_opens_the_list_chooses_from_it_and_puts_it_away() {
    let mut chooser = chooser(Purpose::Save, 15);
    chooser.suggest("holiday");
    assert_eq!(chooser.name.text(), "holiday.f00");
    let field = chooser.layout().filter_box;
    assert_eq!(click(&mut chooser, field), Outcome::Nothing);
    let list = chooser.layout().filter_options.unwrap();
    assert!(list.scrolls(), "fifteen kinds do not all fit");
    assert!(Rect::from(list.frame).bottom() <= field.y, "it opens up");
    assert_eq!(
        Rect::from(list.frame).intersect(chooser.layout().panel),
        list.frame.into()
    );

    let third = open_row(&chooser, 2);
    at(&mut chooser, third);
    assert_eq!(chooser.hovered(), Some(Target::FilterOption(2)));
    assert_eq!(chooser.filter_list.highlighted(), 2);
    assert_eq!(chooser.active_filter(), 0, "pointing chooses nothing");
    assert_eq!(click(&mut chooser, third), Outcome::Nothing);
    assert_eq!(chooser.active_filter(), 2);
    assert_eq!(chooser.name.text(), "holiday.f02");
    assert!(!chooser.filter_list_open());
    assert_eq!(
        chooser
            .browser
            .rows()
            .map(|row| &row.name)
            .collect::<Vec<_>>(),
        ["song.f02"]
    );

    // A press beside the open list only puts it away, whatever is there.
    for behind in [
        chooser.layout().confirm,
        chooser.layout().cancel,
        chooser.layout().name,
        chooser.layout().browser,
    ] {
        click(&mut chooser, field);
        assert!(chooser.filter_list_open());
        use crate::field_input::Host as _;
        // The list covers the near end of what stands above its field.
        let far = Rect::new(behind.right() - 6, behind.y, 4, 4);
        let (x, y) = (f64::from(far.centre_x()), f64::from(far.centre_y()));
        assert!(!chooser.filter_list_holds(x, y));
        assert!(!chooser.focus_text_field_at(x, y));
        assert_eq!(click(&mut chooser, far), Outcome::Nothing);
        assert!(!chooser.filter_list_open());
        assert_eq!(chooser.active_filter(), 2);
    }

    // The field itself puts it away as well.
    click(&mut chooser, field);
    assert!(chooser.filter_list_open());
    click(&mut chooser, field);
    assert!(!chooser.filter_list_open());
}

#[test]
fn the_wheel_scrolls_the_open_list_and_not_the_files_behind_it() {
    let mut chooser = chooser(Purpose::Open, 15);
    let field = chooser.layout().filter_box;
    click(&mut chooser, field);
    let first = open_row(&chooser, 0);
    at(&mut chooser, first);
    assert!(chooser.wheel(Wheel::notches(1)));
    let list = chooser.layout().filter_options.unwrap();
    assert_eq!(list.first, 3);
    assert_eq!(chooser.lay_out(WINDOW).filter_options.unwrap().first, 3);
    assert!(chooser.wheel(Wheel::notches(50)));
    let list = chooser.layout().filter_options.unwrap();
    assert_eq!(list.first + list.rows, 15, "the last kind is in reach");
    let last = open_row(&chooser, 14);
    click(&mut chooser, last);
    assert_eq!(chooser.active_filter(), 14);
    assert_eq!(chooser.browser.scroll.offset(), 0);
}

#[test]
fn tab_goes_round_the_name_the_files_and_the_kinds() {
    let mut chooser = chooser(Purpose::Save, 5);
    let standing = |chooser: &Chooser| (chooser.name_has_keys(), chooser.filter_has_keys());
    assert_eq!(standing(&chooser), (true, false));
    for expected in [(false, false), (false, true), (true, false)] {
        tab(&mut chooser, false);
        assert_eq!(standing(&chooser), expected);
    }
    for expected in [(false, true), (false, false), (true, false)] {
        tab(&mut chooser, true);
        assert_eq!(standing(&chooser), expected);
    }
    // Where files are opened, Tab reaches the list as well, and with nothing
    // but the files it walks the browser's own fields as it always did.
    let mut open = self::chooser(Purpose::Open, 5);
    tab(&mut open, false);
    assert!(open.filter_has_keys());
    tab(&mut open, false);
    assert!(!open.filter_has_keys());
    let mut plain = self::chooser(Purpose::Open, 2);
    tab(&mut plain, false);
    assert_eq!(plain.browser.focus, crate::app::Focus::Filter);
}

#[test]
fn tab_reaches_retry_beside_the_name() {
    let mut chooser = chooser(Purpose::Save, 1);
    chooser.offer_place(Place {
        label: "Recent files".into(),
        when_empty: "Nothing yet".into(),
        items: Vec::new(),
    });
    chooser.set_place_status("Recent files", Some("Drive is offline".into()), true);
    chooser.show_place(0);
    chooser.lay_out(WINDOW);
    let standing = |chooser: &Chooser| (chooser.naming(), chooser.retry_focused);
    assert_eq!(standing(&chooser), (true, false));
    for expected in [(false, false), (false, true), (true, false)] {
        tab(&mut chooser, false);
        assert_eq!(standing(&chooser), expected);
    }
}

#[test]
fn the_keys_answer_the_list_without_reaching_the_name_or_the_files() {
    let mut chooser = chooser(Purpose::Save, 5);
    chooser.suggest("holiday");
    tab(&mut chooser, true);
    assert!(chooser.filter_has_keys());
    use crate::field_input::Host as _;
    assert!(chooser.text_field().is_none());
    chooser.press_key(Key::Down);
    assert_eq!(chooser.active_filter(), 1);
    assert_eq!(chooser.name.text(), "holiday.f01");
    chooser.press_key(Key::Up);
    chooser.press_key(Key::Up);
    assert_eq!(chooser.active_filter(), 0, "the keys do not go round");
    for key in [Key::Delete, Key::Backspace, Key::End] {
        chooser.press_key(key);
    }
    chooser.press_char(TextFieldModifiers::default(), "x");
    assert_eq!(chooser.name.text(), "holiday.f00");
    assert!(chooser.browser.dialog.is_none());

    assert_eq!(space(&mut chooser), Outcome::Nothing);
    assert!(chooser.filter_list_open());
    chooser.press_key(Key::Down);
    chooser.press_key(Key::Down);
    assert_eq!(chooser.active_filter(), 0);
    assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
    assert_eq!(chooser.active_filter(), 2, "Enter takes the marked kind");
    assert_eq!(chooser.name.text(), "holiday.f02");

    space(&mut chooser);
    chooser.press_key(Key::End);
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
    assert!(!chooser.filter_list_open(), "Escape leaves only the list");
    assert_eq!(chooser.active_filter(), 2);
    assert!(chooser.filter_has_keys());
    assert_eq!(chooser.press_key(Key::Escape), Outcome::Cancelled);

    space(&mut chooser);
    tab(&mut chooser, false);
    assert!(!chooser.filter_list_open());
    assert!(chooser.name_has_keys(), "Tab closes the list and goes on");
}

#[test]
fn a_question_puts_the_open_list_away() {
    let mut chooser = chooser(Purpose::Save, 5);
    let field = chooser.layout().filter_box;
    click(&mut chooser, field);
    assert!(chooser.filter_list_open());
    let existing = PathBuf::from(FOLDER).join("holiday.f00");
    chooser.ask_to_replace(existing.clone(), vec![existing]);
    assert!(!chooser.filter_list_open());
    assert!(chooser.question_stands());
}

#[test]
fn the_list_is_painted_over_the_files_and_says_what_it_holds() {
    let mut chooser = chooser(Purpose::Save, 15);
    chooser.use_filter(1);
    let field = chooser.layout().filter_box;
    let closed = painted(&chooser);
    let edge = closed(field.x, field.centre_y());
    tab(&mut chooser, true);
    let focused = painted(&chooser);
    assert_ne!(focused(field.x, field.centre_y()), edge, "the focus shows");

    let found = chooser.default_inventory();
    let node = control_node(&found, "file-chooser-filter");
    assert_eq!(
        (node.role.as_str(), node.label.as_str()),
        ("combobox", "Kind 1")
    );
    assert_eq!(node.value, Some(Value::text("Kind 1", None)));
    assert_eq!(node.interaction.focused, Some(true));
    assert_eq!(node.interaction.expanded, Some(false));

    space(&mut chooser);
    chooser.lay_out(WINDOW);
    let row = open_row(&chooser, 1);
    let open = painted(&chooser);
    assert_eq!(
        open(row.x + 2, row.centre_y()),
        crate::theme::row_selected(),
        "it opens on the chosen kind"
    );
    assert_ne!(
        open(row.x + 2, row.centre_y()),
        closed(row.x + 2, row.centre_y())
    );
    let found = chooser.default_inventory();
    assert!(found.nodes_complete);
    assert_eq!(
        control_node(&found, "file-chooser-filter")
            .interaction
            .expanded,
        Some(true)
    );
    for (label, selected) in [("Kind 0", false), ("Kind 1", true), ("Kind 7", false)] {
        let item = labelled(&found, "menu-item", label);
        assert_eq!(item.interaction.selected, Some(selected), "{label}");
    }
}

#[test]
fn a_save_panel_describes_its_name_and_every_word_it_shows() {
    let mut chooser = chooser(Purpose::Save, 1);
    chooser.suggest("holiday");
    let found = chooser.default_inventory();
    let name = control_node(&found, "file-chooser-name");
    assert_eq!(name.role, "text-field");
    assert_eq!(name.value, chooser.name.inventory_value());
    assert_eq!(name.interaction.focused, Some(true));
    labelled(&found, "text", "Name");
    labelled(&found, "text", &super::paint::title_of(&chooser));
    let folder = chooser_for_folder();
    labelled(&folder.default_inventory(), "text", "Folder");
}

fn chooser_for_folder() -> Chooser {
    chooser(Purpose::Folder, 1)
}

#[test]
fn a_places_rows_say_what_stands_beside_them_with_a_gap_between() {
    let mut chooser = chooser(Purpose::Open, 1);
    chooser.offer_place(Place {
        label: "Recent files".into(),
        when_empty: "Nothing yet".into(),
        items: vec![
            Item {
                id: "long".into(),
                label: "W".repeat(300),
                detail: "M".repeat(300),
            },
            Item {
                id: "short".into(),
                label: "Short".into(),
                detail: "yesterday".into(),
            },
        ],
    });
    chooser.offer_place(Place {
        label: "Nothing here".into(),
        when_empty: "No recent files".into(),
        items: Vec::new(),
    });
    chooser.show_place(0);
    chooser.lay_out(WINDOW);
    labelled(&chooser.default_inventory(), "row", "Short yesterday");
    let row = chooser.layout().items[0].0;
    let pixel = painted(&chooser);
    let inner = row.inset_xy(crate::theme::role_padding(), 0);
    let gap = inner.x + inner.width * 2 / 3;
    let face = pixel(row.x + 1, row.centre_y());
    for x in gap + 1..gap + crate::theme::role_gap() - 1 {
        for y in row.y + 1..row.bottom() - 1 {
            assert_eq!(pixel(x, y), face, "something stands in the gap at {x},{y}");
        }
    }
    chooser.show_place(1);
    chooser.lay_out(WINDOW);
    labelled(&chooser.default_inventory(), "text", "No recent files");
}

#[test]
fn the_waiting_mark_stands_beside_the_verb_and_moves_nothing() {
    for verb in ["Open", "Import selected pictures"] {
        let mut chooser = chooser(Purpose::Open, 1);
        chooser.call_it("Import", verb);
        let idle = chooser.lay_out(WINDOW).confirm;
        chooser.set_confirm_busy(true);
        assert_eq!(chooser.lay_out(WINDOW).confirm, idle);
        let marks = super::paint::spinners(&chooser);
        let mark = *marks
            .iter()
            .find(|mark| mark.intersect(idle) == **mark)
            .expect("the mark on the verb");
        let words = super::paint::confirm_words(idle);
        assert!(words.intersect(mark).is_empty());
        let needed = chooser
            .browser
            .text
            .measure(verb, crate::theme::text_size());
        assert!(needed <= words.width, "{verb}: {needed} in {words:?}");
        let _ = painted(&chooser);
    }
}
