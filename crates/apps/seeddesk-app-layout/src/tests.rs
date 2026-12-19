//! The layer's contract, one tree at a time: where things go, what a press
//! reaches, what is copyable, and what Point at... and the inventory say.

use std::cell::RefCell;
use std::time::Duration;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::shown_text;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget::{Hierarchy, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::scroll_view::ScrollView;
use seeddesk_app_widgets::theme;
use seeddesk_ui::{ButtonState, TARGET_SETTLE};

use crate::{Controls, Host, Insets, Length, Main, Tree, BUTTON_DRAW, HIT_TEST, LABEL_DRAW};

const DEFINED: WidgetSource = widget_source!(Definition);
const ACTED: WidgetSource = widget_source!(Action);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Ok,
    Cancel,
    Chip(usize),
    Name,
    Length,
    Pick,
    Bar,
    Canvas,
    Tick,
}

fn text() -> Text {
    Text::new().expect("the bundled text face")
}

#[derive(Default)]
struct App {
    name: Field,
    length: Field,
    ticked: bool,
    focus: Option<Key>,
    disabled: Vec<Key>,
    painted: RefCell<Vec<Rect>>,
}

impl Host<Key> for App {
    fn state(&self, key: &Key) -> ButtonState {
        if self.disabled.contains(key) {
            ButtonState::Disabled
        } else {
            ButtonState::Idle
        }
    }

    fn focused(&self, key: &Key) -> bool {
        self.focus == Some(*key)
    }

    fn checked(&self, key: &Key) -> bool {
        *key == Key::Tick && self.ticked
    }

    fn field(&self, key: &Key) -> Option<&Field> {
        match key {
            Key::Name => Some(&self.name),
            Key::Length => Some(&self.length),
            _ => None,
        }
    }

    fn paint_custom(&self, canvas: &mut Canvas, _text: &Text, key: Option<&Key>, area: Rect) {
        assert_eq!(key, Some(&Key::Canvas));
        self.painted.borrow_mut().push(area);
        canvas.fill(area, 0xff12_3456);
    }

    fn inspect_custom(
        &self,
        nodes: &mut Hierarchy,
        _key: Option<&Key>,
        area: Rect,
        x: f64,
        y: f64,
    ) {
        let left = Rect::new(area.x, area.y, area.width / 2, area.height);
        if left.holds(x, y) {
            nodes.push_rect("left half", "image", false, left, &[ACTED]);
        }
    }
}

fn foot(tree: &mut Tree<Key>) {
    tree.row(8, |row| {
        row.label("Save the changes?").fill_width();
        row.button(Key::Cancel, "Cancel")
            .fixed_width(80)
            .sources(&[DEFINED, ACTED]);
        row.button(Key::Ok, "Save").fixed_width(80).id("save");
    })
    .fixed_height(32)
    .named("Question", "group");
}

fn payload(tree: &Tree<Key>, app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let mut nodes = Hierarchy::new();
    nodes.push_rect("window", "window", false, tree_area(tree), &[DEFINED]);
    tree.inspect(&mut nodes, x, y, app);
    nodes.finish(x, y)
}

fn tree_area(tree: &Tree<Key>) -> Rect {
    tree.nodes.first().map_or(Rect::EMPTY, |root| root.rect)
}

fn labels(payload: &WidgetInspectionPayload) -> Vec<(String, &'static str, bool)> {
    payload
        .nodes
        .iter()
        .map(|node| (node.label.clone(), node.role, node.interactive))
        .collect()
}

fn centre(area: Rect) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

#[test]
fn a_row_gives_fixed_children_their_room_and_the_filling_one_the_rest() {
    let text = text();
    let mut tree = Tree::new();
    foot(&mut tree);
    tree.place(&text, Rect::new(10, 20, 400, 32), &());
    let (top, tall) = (
        20 + (32 - theme::button_height()) / 2,
        theme::button_height(),
    );
    assert_eq!(tree.rect(&Key::Cancel), Some(Rect::new(242, top, 80, tall)));
    assert_eq!(tree.rect(&Key::Ok), Some(Rect::new(330, top, 80, tall)));
    let words = tree.nodes[1].rect;
    assert_eq!(words.x, 10);
    assert_eq!(words.width, 400 - 2 * 80 - 2 * 8);
    // Narrower than everything wants: the last button is given what is
    // left, and nothing reaches outside the row or covers another.
    tree.place(&text, Rect::new(0, 0, 120, 32), &());
    let cancel = tree.rect(&Key::Cancel).unwrap();
    let ok = tree.rect(&Key::Ok).unwrap();
    assert_eq!((cancel.x, cancel.width), (8, 80));
    assert_eq!((ok.x, ok.width), (96, 24));
    assert!(ok.right() <= 120 && cancel.right() <= ok.x);
}

#[test]
fn weights_share_the_rest_and_the_last_share_meets_the_far_edge() {
    let text = text();
    let mut tree: Tree<Key> = Tree::new();
    tree.row(0, |row| {
        row.spacer().width(Length::Fill(1));
        row.spacer().width(Length::Fill(2));
        row.spacer().width(Length::Fill(1)).max_width(10);
    });
    tree.place(&text, Rect::new(0, 0, 101, 10), &());
    let widths: Vec<i32> = tree.nodes[1..].iter().map(|node| node.rect.width).collect();
    assert_eq!(widths, vec![25, 50, 10]);
    let mut column: Tree<Key> = Tree::new();
    column.column(4, |column| {
        column.spacer().fixed_height(20);
        column.spacer().fill_height();
        column.spacer().fixed_height(20);
    });
    column.place(&text, Rect::new(0, 0, 50, 100), &());
    let heights: Vec<(i32, i32)> = column.nodes[1..]
        .iter()
        .map(|node| (node.rect.y, node.rect.height))
        .collect();
    assert_eq!(heights, vec![(0, 20), (24, 52), (80, 20)]);
}

#[test]
fn centred_children_stand_in_the_middle_and_padding_keeps_its_room() {
    let text = text();
    let mut tree: Tree<Key> = Tree::new();
    tree.padding(Insets::xy(10, 5), |inside| {
        inside
            .row(10, |row| {
                row.button(Key::Ok, "Save").fixed_width(60);
                row.button(Key::Cancel, "Cancel").fixed_width(60);
            })
            .main(Main::Centre);
    });
    tree.place(&text, Rect::new(0, 0, 200, 50), &());
    assert_eq!(tree.nodes[1].rect, Rect::new(10, 5, 180, 40));
    assert_eq!(tree.rect(&Key::Ok).unwrap().x, 10 + (180 - 130) / 2);
    assert_eq!(tree.rect(&Key::Cancel).unwrap().right(), 10 + 25 + 130);
}

fn chips(tree: &mut Tree<Key>, view: ScrollView) {
    tree.scroll(view, |scroll| {
        scroll.wrap(4, 4, |chips| {
            for index in 0..9 {
                chips
                    .button(Key::Chip(index), format!("{index} min"))
                    .fixed_width(60)
                    .fixed_height(20);
            }
        });
    })
    .key(Key::Bar)
    .scrollbar("Preset scrollbar")
    .fixed_height(44);
}

#[test]
fn chips_wrap_onto_lines_and_the_scroll_shows_and_takes_presses_on_only_its_viewport() {
    let text = text();
    let gutter = theme::role_scrollbar_width();
    let width = 3 * 60 + 2 * 4 + gutter;
    let mut tree = Tree::new();
    chips(&mut tree, ScrollView::at(30));
    tree.place(&text, Rect::new(0, 0, width, 44), &());
    // Three across, so nine chips take three lines: 68 pixels in a 44 pixel
    // viewport, scrolled 24 (as far as it goes) of the asked-for 30.
    let (bar, extent) = tree.scrollbar(&Key::Bar).unwrap();
    assert_eq!((extent.content, extent.viewport), (68, 44));
    assert!(bar.is_shown());
    assert_eq!(bar.track, Rect::new(width - gutter, 0, gutter, 44));
    assert_eq!(tree.rect(&Key::Chip(0)), Some(Rect::new(0, -24, 60, 20)));
    assert_eq!(tree.rect(&Key::Chip(3)), Some(Rect::new(0, 0, 60, 20)));
    assert_eq!(tree.rect(&Key::Chip(8)), Some(Rect::new(128, 24, 60, 20)));
    assert_eq!(tree.visible(&Key::Chip(0)), Some(Rect::new(0, 0, 60, 0)));
    assert_eq!(tree.hit(10.0, 2.0), Some(Key::Chip(3)));
    assert_eq!(tree.hit(f64::from(width - 2), 10.0), Some(Key::Bar));
    // Between two chips there is nothing to press, but a wheel there still
    // scrolls them.
    assert_eq!(tree.hit(62.0, 10.0), None);
    assert_eq!(tree.scroll_at(62.0, 10.0), Some(Key::Bar));
    tree.place(&text, Rect::new(0, 0, 9 * 64 + gutter, 44), &());
    let (bar, extent) = tree.scrollbar(&Key::Bar).unwrap();
    assert_eq!(extent.content, 20);
    assert!(!bar.is_shown());
    assert_eq!(tree.rect(&Key::Chip(8)), Some(Rect::new(8 * 64, 0, 60, 20)));
}

#[test]
fn the_natural_size_says_how_tall_wrapped_content_is_at_a_width() {
    let text = text();
    let mut tree = Tree::new();
    tree.column(0, |column| {
        column.wrap(4, 4, |chips| {
            for index in 0..9 {
                chips
                    .button(Key::Chip(index), "chip")
                    .fixed_width(60)
                    .fixed_height(20);
            }
        });
    });
    assert_eq!(tree.natural_size(&text, 9 * 64).1, 20);
    assert_eq!(tree.natural_size(&text, 3 * 64).1, 68);
    assert_eq!(tree.natural_size(&text, 60).1, 9 * 24 - 4);
}

fn settings(tree: &mut Tree<Key>) {
    tree.column(8, |column| {
        column
            .row(8, |line| {
                line.label("Name").role("heading");
                line.field(Key::Name).fixed_width(120);
                line.label("Length").role("heading");
                line.field(Key::Length).fixed_width(120).picker(
                    Key::Pick,
                    date_picker::Kind::Length {
                        longest: 3600,
                        seconds: true,
                    },
                );
                line.check(Key::Tick, "Repeat");
            })
            .fixed_height(theme::field_height());
        column
            .custom(Some(Key::Canvas))
            .named("Drawing", "image")
            .fixed_height(40);
    })
    .named("Countdown settings", "group");
}

#[test]
fn a_picker_button_stands_over_its_fields_end_and_the_words_keep_clear_of_it() {
    let text = text();
    let mut tree = Tree::new();
    settings(&mut tree);
    tree.place(&text, Rect::new(0, 0, 600, 200), &());
    let field = tree.rect(&Key::Length).unwrap();
    let button = tree.rect(&Key::Pick).unwrap();
    assert_eq!(button, date_picker::button(field));
    assert_eq!(
        tree.hit(centre(button).0, centre(button).1),
        Some(Key::Pick)
    );
    assert_eq!(
        tree.hit(f64::from(field.x + 4), centre(field).1),
        Some(Key::Length)
    );
    let words = tree.field_content(&Key::Length).unwrap();
    assert_eq!(words, date_picker::button_text_area(field));
    assert!(words.right() <= button.x);
}

#[test]
fn a_custom_place_is_given_its_room_to_draw_and_describe_as_the_app_likes() {
    let text = text();
    let mut tree = Tree::new();
    settings(&mut tree);
    tree.place(&text, Rect::new(0, 0, 600, 200), &());
    let app = App::default();
    let area = tree.rect(&Key::Canvas).unwrap();
    assert_eq!(area.height, 40);
    let (width, height) = (600, 200);
    let mut bytes = vec![0; (width * height * 4) as usize];
    tree.paint(&mut Canvas::new(&mut bytes, width, height, 1), &text, &app);
    assert_eq!(*app.painted.borrow(), vec![area]);
    let at = |x: i32, y: i32| {
        let start = ((y * width + x) * 4) as usize;
        u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
    };
    assert_eq!(at(area.x + 1, area.y + 1) & 0x00ff_ffff, 0x12_3456);
    let (x, y) = (f64::from(area.x + 2), f64::from(area.y + 2));
    let answer = labels(&payload(&tree, &app, x, y).unwrap());
    assert_eq!(
        answer,
        vec![
            ("window".to_owned(), "window", false),
            ("Countdown settings".to_owned(), "group", false),
            ("Drawing".to_owned(), "image", false),
            ("left half".to_owned(), "image", false),
        ]
    );
    assert_eq!(tree.hit(x, y), Some(Key::Canvas));
}

#[test]
fn point_at_reports_the_shared_painter_the_hit_test_and_the_apps_own_sites() {
    let text = text();
    let mut tree = Tree::new();
    foot(&mut tree);
    tree.place(&text, Rect::new(0, 0, 400, 32), &());
    let app = App {
        disabled: vec![Key::Ok],
        ..App::default()
    };
    let (x, y) = centre(tree.rect(&Key::Cancel).unwrap());
    let answer = payload(&tree, &app, x, y).unwrap();
    assert_eq!(
        labels(&answer),
        vec![
            ("window".to_owned(), "window", false),
            ("Question".to_owned(), "group", false),
            ("Cancel".to_owned(), "button", true),
        ]
    );
    assert_eq!(
        answer.nodes[2].sources,
        vec![DEFINED, ACTED, BUTTON_DRAW, HIT_TEST]
    );
    // A disabled button is reported, as something not to press.
    let (x, y) = centre(tree.rect(&Key::Ok).unwrap());
    assert_eq!(
        labels(&payload(&tree, &app, x, y).unwrap())[2],
        ("Save".to_owned(), "button", false)
    );
    // Words are reported where they are drawn, and from the painter that
    // drew them; the row nobody named is not reported at all.
    let answer = payload(&tree, &app, 20.0, 16.0).unwrap();
    assert_eq!(answer.nodes[2].label, "Save the changes?");
    assert_eq!(answer.nodes[2].sources, vec![LABEL_DRAW]);
    assert!(payload(&tree, &app, 500.0, 16.0).is_none());
}

#[test]
fn fields_report_what_is_typed_in_them_and_their_picker_and_scrollbars_are_named() {
    let text = text();
    let mut tree = Tree::new();
    settings(&mut tree);
    tree.place(&text, Rect::new(0, 0, 600, 200), &());
    let mut app = App::default();
    app.name.set("Tea");
    let (x, y) = centre(tree.rect(&Key::Name).unwrap());
    let answer = labels(&payload(&tree, &app, x, y).unwrap());
    assert_eq!(answer[2], ("Tea".to_owned(), "text-field", true));
    let (x, y) = centre(tree.rect(&Key::Pick).unwrap());
    let answer = labels(&payload(&tree, &app, x, y).unwrap());
    assert_eq!(answer.len(), 4);
    assert_eq!(answer[2].1, "text-field");
    assert!(answer[3].2, "the picker button is pressable: {answer:?}");
    let mut tree = Tree::new();
    chips(&mut tree, ScrollView::new());
    tree.place(&text, Rect::new(0, 0, 200, 44), &());
    let (x, y) = centre(tree.rect(&Key::Bar).unwrap());
    let answer = labels(&payload(&tree, &app, x, y).unwrap());
    assert_eq!(
        answer.last().unwrap(),
        &("Preset scrollbar".to_owned(), "scrollbar", true)
    );
}

#[test]
fn the_inventory_finds_every_control_with_its_identity_focus_and_tick() {
    let text = text();
    let mut tree = Tree::new();
    tree.column(8, |column| {
        settings(column);
        foot(column);
    });
    let window = Rect::new(0, 0, 600, 200);
    tree.place(&text, window, &());
    let mut app = App {
        ticked: true,
        focus: Some(Key::Name),
        ..App::default()
    };
    app.name.set("Tea");
    let mut points = Vec::new();
    tree.probes(&mut points, window, &app);
    let mut found = seeddesk_app_ui::inventory::collect(
        "test",
        u32::MAX,
        points,
        |x, y| payload(&tree, &app, x, y),
        &[],
        |node| {
            tree.interaction(node, &app)
                .unwrap_or_else(|| node.interaction())
        },
    );
    tree.identify(&mut found, &app);
    assert!(found.nodes_complete);
    let node = |label: &str, role: &str| {
        found
            .nodes
            .iter()
            .find(|node| node.label == label && node.role == role)
            .unwrap_or_else(|| panic!("no {role} {label}: {:#?}", found.nodes))
    };
    let save = node("Save", "button");
    assert_eq!(save.control_id.as_deref(), Some("save"));
    assert!(save.interaction.enabled && save.interaction.supports_press);
    assert_eq!(save.interaction.focused, Some(false));
    let name = node("Tea", "text-field");
    assert_eq!(name.interaction.focused, Some(true));
    assert!(name.value.is_some());
    assert_eq!(node("Repeat", "checkbox").interaction.checked, Some(true));
    for (label, role) in [
        ("Cancel", "button"),
        ("Name", "heading"),
        ("Length", "heading"),
        ("Drawing", "image"),
        ("Save the changes?", "text"),
        ("Question", "group"),
        ("Countdown settings", "group"),
    ] {
        node(label, role);
    }
    let group = found
        .nodes
        .iter()
        .position(|node| node.label == "Question")
        .unwrap();
    let cancel = found
        .nodes
        .iter()
        .position(|node| node.label == "Cancel")
        .unwrap();
    assert!(group < cancel);
    assert_eq!(found.nodes[cancel].parent, Some(group));
}

#[test]
fn button_text_is_the_controls_and_label_text_is_plain_copyable_text() {
    let text = text();
    let mut tree = Tree::new();
    foot(&mut tree);
    tree.place(&text, Rect::new(0, 0, 400, 32), &());
    let mut bytes = vec![0; 400 * 32 * 4];
    let ((), shown) = shown_text::recording(Vec::new(), (1, (400, 32)), || {
        tree.paint(&mut Canvas::new(&mut bytes, 400, 32, 1), &text, &());
    });
    let lines: Vec<(&str, bool)> = shown
        .lines()
        .iter()
        .map(|line| (&*line.text, line.control))
        .collect();
    assert!(lines.contains(&("Save the changes?", false)), "{lines:?}");
    assert!(lines.contains(&("Cancel", true)), "{lines:?}");
    let (x, y) = centre(tree.rect(&Key::Ok).unwrap());
    assert_eq!(
        shown.control_text_at(x as f32, y as f32).as_deref(),
        Some("Save")
    );
}

#[test]
fn a_typed_field_is_never_recorded_as_shown_text() {
    let text = text();
    let mut tree = Tree::new();
    settings(&mut tree);
    tree.place(&text, Rect::new(0, 0, 600, 200), &());
    let mut app = App::default();
    app.name.set("Earl Grey");
    let mut bytes = vec![0; 600 * 200 * 4];
    let ((), shown) = shown_text::recording(Vec::new(), (1, (600, 200)), || {
        tree.paint(&mut Canvas::new(&mut bytes, 600, 200, 1), &text, &app);
    });
    assert!(shown.lines().iter().all(|line| &*line.text != "Earl Grey"));
    assert!(shown.lines().iter().any(|line| &*line.text == "Name"));
}

#[test]
fn tab_walks_the_controls_in_the_trees_order_and_round_at_the_ends() {
    let text = text();
    let mut tree = Tree::new();
    tree.column(8, |column| {
        settings(column);
        foot(column);
    });
    tree.place(&text, Rect::new(0, 0, 600, 200), &());
    assert_eq!(
        tree.focus_order(),
        vec![Key::Name, Key::Length, Key::Tick, Key::Cancel, Key::Ok]
    );
    let usable = |key: &Key| *key != Key::Cancel;
    assert_eq!(tree.next_focus(None, true, usable), Some(Key::Name));
    assert_eq!(
        tree.next_focus(Some(&Key::Tick), true, usable),
        Some(Key::Ok)
    );
    assert_eq!(
        tree.next_focus(Some(&Key::Ok), true, usable),
        Some(Key::Name)
    );
    assert_eq!(
        tree.next_focus(Some(&Key::Name), false, usable),
        Some(Key::Ok)
    );
    assert_eq!(tree.next_focus(None, false, usable), Some(Key::Ok));
    let geometry = tree.focus_geometry(&Key::Name, "name").unwrap();
    assert_eq!(geometry.target, "name");
    assert!(!geometry.offscreen);
}

#[test]
fn a_press_acts_only_on_the_control_it_began_on() {
    let text = text();
    let mut tree = Tree::new();
    foot(&mut tree);
    tree.place(&text, Rect::new(0, 0, 400, 32), &());
    let now = seeddesk_ui::clock::behaviour();
    let mut controls = Controls::new();
    let (ok_x, ok_y) = centre(tree.rect(&Key::Ok).unwrap());
    let (cancel_x, cancel_y) = centre(tree.rect(&Key::Cancel).unwrap());
    controls.pointer_moved(&tree, ok_x, ok_y, now);
    assert_eq!(controls.press(&tree, now), Some(Key::Ok));
    assert_eq!(
        controls.state(&tree, &Key::Ok, true, now),
        ButtonState::Pressed
    );
    assert_eq!(controls.focused(), Some(&Key::Ok));
    controls.pointer_moved(&tree, cancel_x, cancel_y, now);
    assert_eq!(controls.release(&tree, now), None);
    controls.press(&tree, now);
    assert_eq!(controls.release(&tree, now), Some(Key::Cancel));
    controls.press(&tree, now);
    controls.pointer_left();
    controls.pointer_moved(&tree, cancel_x, cancel_y, now);
    assert_eq!(controls.release(&tree, now), None);
}

#[test]
fn a_control_an_automatic_change_moved_stays_inactive_for_the_settling_time() {
    let text = text();
    let now = seeddesk_ui::clock::behaviour();
    let mut tree = Tree::new();
    foot(&mut tree);
    tree.place(&text, Rect::new(0, 0, 400, 32), &());
    let mut controls = Controls::new();
    controls.observe(&tree, 0, now);
    // The person widened the window: still the same cause, nothing settles.
    tree.place(&text, Rect::new(0, 0, 420, 32), &());
    controls.observe(&tree, 0, now);
    assert_eq!(controls.wait(now), None);
    // A notice arrived on its own and pushed the row down.
    tree.place(&text, Rect::new(0, 40, 420, 32), &());
    controls.observe(&tree, 1, now);
    let (x, y) = centre(tree.rect(&Key::Ok).unwrap());
    controls.pointer_moved(&tree, x, y, now);
    assert_eq!(
        controls.state(&tree, &Key::Ok, true, now),
        ButtonState::Disabled
    );
    assert_eq!(controls.hovered(&tree, now), None);
    assert_eq!(controls.press(&tree, now), None);
    let later = now + TARGET_SETTLE;
    assert_eq!(controls.release(&tree, later), None);
    assert_eq!(controls.wait(now), Some(TARGET_SETTLE));
    assert!(!controls.expire(now + TARGET_SETTLE - Duration::from_millis(1)));
    assert!(controls.expire(later));
    assert_eq!(controls.press(&tree, later), Some(Key::Ok));
    assert_eq!(controls.release(&tree, later), Some(Key::Ok));
}

#[test]
fn a_deeply_nested_tree_is_measured_once_per_width_it_is_given() {
    fn nest(tree: &mut Tree<Key>, depth: usize) {
        tree.row(4, |row| {
            row.label("words");
            if depth > 0 {
                row.column(2, |column| {
                    column.paragraph("a few words that wrap");
                    nest(column, depth - 1);
                })
                .fill_width();
            }
        });
    }
    let text = text();
    let mut tree = Tree::new();
    nest(&mut tree, 20);
    tree.place(&text, Rect::new(0, 0, 2000, 4000), &());
    // Each row asks each child about two widths at most: what the row could
    // give it and what it gave. Asking again at every level would be
    // millions.
    assert!(
        tree.sizes.measured() <= tree.nodes.len() * 3,
        "{} sizes for {} nodes",
        tree.sizes.measured(),
        tree.nodes.len()
    );
}
