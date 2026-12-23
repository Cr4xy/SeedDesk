//! A page made of several, without a window: which tab is shown, what each
//! tab is told and in which of its coordinates, and what the window reads
//! back about the strip.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::icon::Common;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::commands::{Command, Table};
use seeddesk_app_widgets::field_input::{Clipboard, Input};
use seeddesk_app_widgets::keys::{self, KeyPress};
use seeddesk_app_window::shell::Key;
use seeddesk_ui::accessibility::pointer::{PointerOperation, PointerRectangle, PointerTarget};
use seeddesk_ui::ButtonState;
use serde_json::Value;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::PointerEventKind;

use super::{strip_height, Tabbed, NEXT_TAB, PREVIOUS_TAB, TAB_COMMANDS};
use crate::activation::Show;
use crate::page::{Page, Tab, TabbedEntry};

const ENTRY: TabbedEntry = TabbedEntry {
    title: "Network",
    tabs: &[
        Tab {
            title: "Connections",
            section: "one",
            settings: &["Setting of one"],
            synonyms: &[],
        },
        Tab {
            title: "Network activity",
            section: "two",
            settings: &["Setting of two"],
            synonyms: &[],
        },
    ],
};

const FAKE_COLOUR: u32 = 0xff11_2233;

#[derive(Clone, Debug, PartialEq)]
enum Told {
    Size(i32, i32),
    Focus(bool),
    Moved(f64, f64),
    Pressed(f64, f64),
    Released(f64, f64),
    Left,
    Key(Keysym),
    Command(u32),
    Polled(bool),
    Shown(String),
    Revealed(String),
    Assistance(bool),
    Assisted(PointerTarget, PointerOperation, (f64, f64)),
    BeforeCommands(Keysym),
}

type Log = Rc<RefCell<Vec<(usize, Told)>>>;

struct Fake {
    index: usize,
    log: Log,
    visibility: Rc<RefCell<Vec<(usize, bool)>>>,
}

impl Fake {
    fn tell(&self, told: Told) {
        self.log.borrow_mut().push((self.index, told));
    }
}

/// The one control every fake tab offers, in the tab's own coordinates.
fn fake_target() -> PointerTarget {
    PointerTarget {
        identity: "button".into(),
        revision: 3,
        rectangle: PointerRectangle {
            x: 10,
            y: 0,
            width: 80,
            height: 30,
        },
        operations: PointerOperation::PrimaryClick.capability(),
        control: Default::default(),
    }
}

impl Page for Fake {
    fn observe_pointer_assistance(&mut self, enabled: bool) {
        self.tell(Told::Assistance(enabled));
    }
    fn pointer_target(&self, x: f64, y: f64) -> Option<PointerTarget> {
        Some(fake_target()).filter(|target| target.rectangle.contains(x, y))
    }
    fn assist_pointer(
        &mut self,
        target: &PointerTarget,
        operation: PointerOperation,
        position: (f64, f64),
    ) -> bool {
        self.tell(Told::Assisted(target.clone(), operation, position));
        true
    }
    fn key_before_commands(&mut self, _: &mut Input, key: &Key<'_>) -> bool {
        self.tell(Told::BeforeCommands(key.event.keysym));
        key.repeat
    }
    fn commands(&self) -> Table<u32> {
        Table::new([Command::new(7, "Fake action", Common::Grip)])
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.tell(Told::Command(action));
        true
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.tell(Told::Size(width, height));
    }
    fn set_scale(&mut self, _: i32) {}
    fn shown(&mut self, shown: bool) {
        self.visibility.borrow_mut().push((self.index, shown));
    }
    fn poll(&mut self, input: Option<&mut Input>, _: Instant) -> bool {
        self.tell(Told::Polled(input.is_some()));
        false
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        canvas.clear(FAKE_COLOUR);
    }
    fn key(&mut self, _: &mut Input, event: &KeyEvent, _: Modifiers) -> bool {
        self.tell(Told::Key(event.keysym));
        true
    }
    fn keyboard_focus(&mut self, _: &mut Input, focused: bool) -> bool {
        self.tell(Told::Focus(focused));
        true
    }
    fn pointer(
        &mut self,
        _: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        _: Modifiers,
    ) -> bool {
        self.tell(match kind {
            PointerEventKind::Press { .. } => Told::Pressed(x, y),
            PointerEventKind::Release { .. } => Told::Released(x, y),
            PointerEventKind::Leave { .. } => Told::Left,
            _ => Told::Moved(x, y),
        });
        true
    }
    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        Some(ButtonState::Hovered)
    }
    fn reveal(&mut self, setting: &str) -> bool {
        self.tell(Told::Revealed(setting.to_owned()));
        true
    }
    fn show(&mut self, ask: &Show) -> bool {
        self.tell(Told::Shown(ask.section.clone()));
        // A part of the first tab no tab is named for, as the Keyboard page's
        // application shortcuts are, and a section nothing here knows.
        match ask.section.as_str() {
            "part-of-one" => self.index == 0,
            "somewhere else" => false,
            _ => true,
        }
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<Value> {
        Some(serde_json::json!({
            "build_id": "test",
            "nodes": [{
                "label": format!("Fake control of tab {}", self.index),
                "role": "button",
                "interactive": true,
                "sources": [],
                "region": {"spans": [{"rectangle": {
                    "x": ((x as i64) - 1) * 1024,
                    "y": ((y as i64) - 1) * 1024,
                    "width": 2048,
                    "height": 2048
                }, "coverage": 255}]}
            }]
        }))
    }
    fn inventory(&mut self, _: u32) -> Option<Value> {
        Some(serde_json::json!({
            "build_id": "test",
            "nodes_total": 2,
            "nodes_complete": true,
            "nodes": [
                {"label": "Fake page", "role": "page", "parent": null,
                 "value": {"kind": "scope", "complete": true, "modal": null},
                 "interaction": {"interactive": false, "enabled": false, "supports_press": false},
                 "sources": [],
                 "region": {"spans": [{"rectangle": {"x": 0, "y": 0, "width": 10240, "height": 10240}, "coverage": 255}]}},
                {"label": "Fake control", "role": "button", "parent": 0, "control_id": "fake",
                 "interaction": {"interactive": true, "enabled": true, "supports_press": true},
                 "sources": [],
                 "region": {"spans": [{"rectangle": {"x": 1024, "y": 2048, "width": 2048, "height": 2048}, "coverage": 255}]}}
            ]
        }))
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Harness {
    page: Tabbed,
    input: Input,
    log: Log,
    visibility: Rc<RefCell<Vec<(usize, bool)>>>,
}

impl Harness {
    fn new() -> Self {
        let log: Log = Rc::default();
        let visibility: Rc<RefCell<Vec<(usize, bool)>>> = Rc::default();
        let pages = (0..ENTRY.tabs.len())
            .map(|index| {
                Box::new(Fake {
                    index,
                    log: log.clone(),
                    visibility: visibility.clone(),
                }) as Box<dyn Page>
            })
            .collect();
        let mut page = Tabbed::new(Text::new().unwrap(), ENTRY, pages);
        page.resized(600, 400);
        Self {
            page,
            input: Input::new(Clipboard::default()),
            log,
            visibility,
        }
    }

    fn chosen(&self) -> &'static str {
        self.page.entry.tabs[self.page.chosen].title
    }

    fn told(&self) -> Vec<(usize, Told)> {
        std::mem::take(&mut *self.log.borrow_mut())
    }

    /// The same, without the keyboard changing hands, which the first call
    /// lending the text-field controller settles as a page opens.
    fn told_without_focus(&self) -> Vec<(usize, Told)> {
        self.told()
            .into_iter()
            .filter(|(_, told)| !matches!(told, Told::Focus(_)))
            .collect()
    }

    fn pointer(&mut self, kind: PointerEventKind, x: f64, y: f64) {
        self.page
            .pointer(&mut self.input, &kind, (x, y), Modifiers::default());
    }

    fn click(&mut self, x: f64, y: f64) {
        self.pointer(crate::test_support::pointer_motion(0), x, y);
        self.pointer(crate::test_support::left_press(0), x, y);
        self.pointer(crate::test_support::left_release(0), x, y);
    }

    fn tab_centre(&self, index: usize) -> (f64, f64) {
        crate::test_support::rect_centre(self.page.strip().slots[index].visible)
    }

    fn focus_events(&self) -> Vec<(usize, Told)> {
        self.told()
            .into_iter()
            .filter(|(_, told)| matches!(told, Told::Focus(_)))
            .collect()
    }

    fn click_tab(&mut self, index: usize) {
        let (x, y) = self.tab_centre(index);
        self.click(x, y);
    }

    fn command_for(&self, keysym: Keysym, modifiers: Modifiers) -> Option<u32> {
        let press = KeyPress::read(keysym.raw(), None, keys::modifiers(modifiers));
        self.page
            .commands()
            .matching(&press, keysym.raw())
            .map(|command| command.action)
    }

    fn show(&mut self, section: &str) {
        self.page.show(&Show {
            section: section.to_owned(),
            device: None,
        });
    }
}

fn top() -> f64 {
    f64::from(strip_height())
}

#[test]
fn every_tab_is_given_the_box_below_the_strip() {
    let harness = Harness::new();
    let height = 400 - strip_height();
    assert_eq!(
        harness.told(),
        [(0, Told::Size(600, height)), (1, Told::Size(600, height))]
    );
    assert_eq!(harness.chosen(), "Connections");
}

#[test]
fn the_pointer_reaches_the_chosen_tab_in_its_own_coordinates() {
    let mut harness = Harness::new();
    harness.told();
    harness.pointer(PointerEventKind::Motion { time: 0 }, 100.0, top() + 50.0);
    harness.pointer(PointerEventKind::Motion { time: 0 }, 100.0, 5.0);
    assert_eq!(
        harness.told_without_focus(),
        [(0, Told::Moved(100.0, 50.0)), (0, Told::Left)],
        "moving onto the strip leaves the tab, as leaving the window would"
    );
}

#[test]
fn a_press_held_on_a_tab_stays_the_tabs_over_the_strip() {
    let mut harness = Harness::new();
    harness.pointer(crate::test_support::pointer_motion(0), 100.0, top() + 50.0);
    harness.pointer(crate::test_support::left_press(0), 100.0, top() + 50.0);
    harness.told();
    harness.pointer(crate::test_support::pointer_motion(0), 100.0, 5.0);
    harness.pointer(crate::test_support::left_release(0), 100.0, 5.0);
    assert_eq!(
        harness.told(),
        [
            (0, Told::Moved(100.0, 5.0 - top())),
            (0, Told::Released(100.0, 5.0 - top())),
            (0, Told::Left),
        ]
    );
    assert_eq!(harness.chosen(), "Connections");
}

#[test]
fn a_tab_pressed_on_the_strip_is_shown_and_given_the_keyboard() {
    let mut harness = Harness::new();
    harness.told();
    harness.click_tab(1);
    assert_eq!(harness.chosen(), "Network activity");
    let focus = harness.focus_events();
    assert_eq!(
        focus[focus.len() - 2..],
        [(0, Told::Focus(false)), (1, Told::Focus(true))],
        "the tab losing the keyboard is told before the tab gaining it: {focus:?}"
    );
    harness.pointer(crate::test_support::pointer_motion(0), 30.0, top() + 30.0);
    assert_eq!(harness.told(), [(1, Told::Moved(30.0, 30.0))]);
}

#[test]
fn a_press_released_off_the_tab_it_began_on_chooses_nothing() {
    let mut harness = Harness::new();
    let (x, y) = harness.tab_centre(1);
    harness.pointer(crate::test_support::left_press(0), x, y);
    harness.pointer(crate::test_support::left_release(0), x, top() + 100.0);
    assert_eq!(harness.chosen(), "Connections");
}

#[test]
fn a_tab_not_shown_is_polled_without_the_keyboard() {
    let mut harness = Harness::new();
    harness.told();
    harness.page.poll(Some(&mut harness.input), Instant::now());
    let polled: Vec<_> = harness
        .told()
        .into_iter()
        .filter(|(_, told)| matches!(told, Told::Polled(_)))
        .collect();
    assert_eq!(polled, [(0, Told::Polled(true)), (1, Told::Polled(false))]);
}

#[test]
fn a_page_without_the_keyboard_gives_it_to_no_tab() {
    let mut harness = Harness::new();
    harness.told();
    harness.page.keyboard_focus(&mut harness.input, false);
    assert_eq!(
        harness.told(),
        [(1, Told::Focus(false)), (0, Told::Focus(false))],
        "every tab assumed the keyboard as it opened"
    );
    harness.click_tab(1);
    assert!(
        !harness
            .told()
            .iter()
            .any(|(_, told)| matches!(told, Told::Focus(_))),
        "nobody has the keyboard to hand over"
    );
    harness.page.keyboard_focus(&mut harness.input, true);
    assert_eq!(harness.told(), [(1, Told::Focus(true))]);
}

#[test]
fn ctrl_tab_steps_round_the_tabs_through_the_window_commands() {
    let mut harness = Harness::new();
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let ctrl_shift = Modifiers {
        shift: true,
        ..ctrl
    };
    let next = harness.command_for(Keysym::Tab, ctrl);
    assert_eq!(next, Some(NEXT_TAB));
    assert_eq!(
        harness.command_for(Keysym::ISO_Left_Tab, ctrl_shift),
        Some(PREVIOUS_TAB),
        "Shift+Tab arrives as the left tab"
    );
    assert_eq!(harness.command_for(Keysym::Tab, Modifiers::default()), None);

    assert!(harness.page.command(&mut harness.input, NEXT_TAB));
    assert_eq!(harness.chosen(), "Network activity");
    assert!(harness.page.command(&mut harness.input, NEXT_TAB));
    assert_eq!(harness.chosen(), "Connections", "round the end");
    assert!(harness.page.command(&mut harness.input, PREVIOUS_TAB));
    assert_eq!(harness.chosen(), "Network activity");
}

#[test]
fn a_tabs_commands_reach_it_and_no_other() {
    let mut harness = Harness::new();
    let first =
        crate::test_support::command_by_name(&harness.page.commands(), "Fake action").action;
    assert_eq!(first, TAB_COMMANDS + 7);
    harness.told();
    assert!(harness.page.command(&mut harness.input, first));
    assert_eq!(harness.told_without_focus(), [(0, Told::Command(7))]);

    harness.page.command(&mut harness.input, NEXT_TAB);
    harness.told();
    assert!(!harness.page.command(&mut harness.input, first));
    assert_eq!(harness.told(), [], "the first tab is no longer shown");
    let second =
        crate::test_support::command_by_name(&harness.page.commands(), "Fake action").action;
    assert!(harness.page.command(&mut harness.input, second));
    assert_eq!(harness.told(), [(1, Told::Command(7))]);
}

#[test]
fn an_ask_or_a_search_result_shows_the_tab_it_names() {
    let mut harness = Harness::new();
    harness.told();
    harness.show("two");
    assert_eq!(harness.chosen(), "Network activity");
    assert_eq!(harness.told(), [(1, Told::Shown("two".into()))]);
    // The keyboard follows at the next turn of the loop, which lends the
    // text-field controller.
    harness.page.poll(Some(&mut harness.input), Instant::now());
    let focus = harness.focus_events();
    assert_eq!(focus.last(), Some(&(1, Told::Focus(true))), "{focus:?}");

    harness.show("one");
    assert_eq!(harness.chosen(), "Connections", "the page's own section");
    harness.page.reveal("Setting of two");
    assert_eq!(harness.chosen(), "Network activity");
    assert!(harness
        .told()
        .contains(&(1, Told::Revealed("Setting of two".into()))));

    harness.show("somewhere else");
    assert_eq!(
        harness.chosen(),
        "Network activity",
        "an ask for no tab leaves the tab shown"
    );
}

#[test]
fn an_ask_only_one_tabs_own_page_knows_shows_that_tab() {
    let mut harness = Harness::new();
    harness.show("two");
    assert_eq!(harness.chosen(), "Network activity");
    harness.told();
    harness.show("part-of-one");
    assert_eq!(harness.chosen(), "Connections");
    assert!(harness
        .told()
        .contains(&(0, Told::Shown("part-of-one".into()))));
}

#[test]
fn a_tab_the_pointer_was_over_hears_it_left_when_another_is_shown() {
    let mut harness = Harness::new();
    harness.pointer(PointerEventKind::Motion { time: 0 }, 100.0, top() + 50.0);
    harness.show("two");
    harness.told();
    harness.pointer(PointerEventKind::Motion { time: 0 }, 101.0, top() + 50.0);
    assert_eq!(
        harness.told_without_focus(),
        [(0, Told::Left), (1, Told::Moved(101.0, 50.0))]
    );
}

#[test]
fn point_at_names_the_tab_under_the_pointer_and_lowers_a_tabs_answer() {
    let mut harness = Harness::new();
    let (x, y) = harness.tab_centre(1);
    let answer = harness.page.inspect(x, y).unwrap();
    let nodes = answer["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["label"], "Network tabs");
    assert_eq!(nodes[0]["role"], "tab-list");
    assert_eq!(nodes[1]["label"], "Network activity");
    assert_eq!(nodes[1]["role"], "tab");

    let answer = harness.page.inspect(50.0, top() + 20.0).unwrap();
    let node = &answer["nodes"][0];
    assert_eq!(node["label"], "Fake control of tab 0");
    assert_eq!(
        node["region"]["spans"][0]["rectangle"]["y"],
        (19 + i64::from(strip_height())) * 1024
    );
}

#[test]
fn the_inventory_holds_the_strip_and_the_shown_tab_and_counts_everything() {
    let mut harness = Harness::new();
    let inventory = harness.page.inventory(128).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["role"], "tab-list");
    assert_eq!(nodes[0]["label"], "Network tabs");
    assert_eq!(nodes[0]["parent"], Value::Null);
    assert_eq!(nodes[1]["label"], "Connections");
    assert_eq!(nodes[1]["interaction"]["selected"], true);
    assert_eq!(nodes[2]["label"], "Network activity");
    assert_eq!(nodes[2]["interaction"]["selected"], false);
    assert_eq!(nodes[2]["parent"], 0);
    assert_eq!(nodes[2]["control_id"], "page-tab-two");

    // The shown tab's root stays a root, still stating its window state, and
    // the rest of it keeps its own parents.
    assert_eq!(nodes[3]["label"], "Fake page");
    assert_eq!(nodes[3]["parent"], Value::Null);
    assert_eq!(nodes[3]["value"]["kind"], "scope");
    assert_eq!(nodes[4]["label"], "Fake control");
    assert_eq!(nodes[4]["parent"], 3);
    assert_eq!(
        nodes[4]["region"]["spans"][0]["rectangle"]["y"],
        (2 + i64::from(strip_height())) * 1024
    );
    assert_eq!(inventory["nodes_total"], nodes.len());
    assert_eq!(inventory["nodes_complete"], true);

    // What the inventory says about a tab is what **Point at...** says about
    // it, which is how whoever read the one knows the other is the same tab.
    let (x, y) = harness.tab_centre(1);
    let answer = harness.page.inspect(x, y).unwrap();
    let pointed = &answer["nodes"][1];
    assert_eq!(pointed["region"], nodes[2]["region"]);
    assert_eq!(pointed["sources"], nodes[2]["sources"]);
    assert_eq!(answer["nodes"][0]["sources"], nodes[0]["sources"]);
}

#[test]
fn an_inventory_too_small_for_everything_says_so() {
    let mut harness = Harness::new();
    let inventory = harness.page.inventory(4).unwrap();
    assert_eq!(inventory["nodes"].as_array().unwrap().len(), 4);
    assert_eq!(inventory["nodes_total"], 5);
    assert_eq!(inventory["nodes_complete"], false);
}

#[test]
fn the_shown_tab_is_drawn_below_the_strip_at_the_screens_scale() {
    let mut harness = Harness::new();
    harness.page.set_scale(2);
    let (width, height) = (600 * 2, 400 * 2);
    let frame = crate::test_support::Frame::render(width, height, 2, |canvas| {
        harness.page.paint(canvas);
    });
    let below = strip_height() * 2;
    assert_ne!(frame.pixel(width - 1, below - 1), FAKE_COLOUR);
    assert_eq!(frame.pixel(0, below), FAKE_COLOUR);
    assert_eq!(frame.pixel(width - 1, height - 1), FAKE_COLOUR);
}

#[test]
fn a_tab_is_found_by_its_type() {
    let mut harness = Harness::new();
    assert_eq!(
        harness.page.find_mut::<Fake>().map(|fake| fake.index),
        Some(0)
    );
}

#[test]
fn german_tab_labels_keep_the_selected_section_and_command_actions() {
    use seeddesk_app_services::regional::{self, Language, Preferences};
    let command_actions = |harness: &Harness| {
        harness
            .page
            .commands()
            .commands
            .into_iter()
            .map(|command| command.action)
            .collect::<Vec<_>>()
    };
    regional::with_preferences(&Preferences::default(), || {
        let mut harness = Harness::new();
        harness.show("two");
        let actions = command_actions(&harness);
        crate::test_support::with_language(Language::German, || {
            harness.page.appearance_changed();
            harness.page.resized(900, 600);
            assert_eq!(harness.chosen(), "Network activity");
            let inventory = harness.page.inventory(100).unwrap();
            let nodes = inventory["nodes"].as_array().unwrap();
            assert_eq!(nodes[0]["label"], "Tabs für Netzwerk");
            assert_eq!(nodes[2]["label"], "Netzwerkaktivität");
            assert_eq!(nodes[2]["control_id"], "page-tab-two");
            assert_eq!(nodes[2]["interaction"]["selected"], true);
            assert_eq!(command_actions(&harness), actions);
            // Canonical section dispatch still reaches the same child in German.
            harness.told();
            harness.show("one");
            assert_eq!(harness.chosen(), "Connections");
            assert!(harness.told().contains(&(0, Told::Shown("one".into()))));
        });
    });
}

#[test]
fn visibility_follows_outer_page_and_selected_tab_without_reactivating_hidden_tabs() {
    let mut harness = Harness::new();
    harness.page.shown(true);
    assert_eq!(harness.visibility.take(), vec![(0, true), (1, false)]);
    assert!(harness.page.choose(1));
    assert_eq!(harness.visibility.take(), vec![(0, false), (1, true)]);
    harness.page.shown(false);
    assert_eq!(harness.visibility.take(), vec![(0, false), (1, false)]);
    assert!(harness.page.choose(0));
    assert_eq!(harness.visibility.take(), vec![(1, false), (0, false)]);
    harness.page.shown(true);
    assert_eq!(harness.visibility.take(), vec![(0, true), (1, false)]);
    harness.page.closing();
    assert_eq!(harness.visibility.take(), vec![(0, false), (1, false)]);
}

#[test]
fn an_assisted_pointer_reaches_the_chosen_tabs_control_where_the_page_shows_it() {
    let mut harness = Harness::new();
    let (x, y) = (20.0, top() + 5.0);
    let target = harness
        .page
        .pointer_target(x, y)
        .expect("the tab's control");
    assert_eq!(
        target.rectangle,
        PointerRectangle {
            y: strip_height(),
            ..fake_target().rectangle
        }
    );
    harness.told();
    assert!(harness
        .page
        .assist_pointer(&target, PointerOperation::PrimaryClick, (x, y)));
    assert_eq!(
        harness.told(),
        [(
            0,
            Told::Assisted(fake_target(), PointerOperation::PrimaryClick, (x, 5.0))
        )],
        "the tab is handed back its own target, in its own coordinates"
    );
    assert_eq!(
        harness.page.pointer_target(x, top() - 1.0),
        None,
        "the strip is not the tab's"
    );

    harness.show("two");
    harness.told();
    assert_ne!(
        harness
            .page
            .pointer_target(x, y)
            .map(|other| other.identity),
        Some(target.identity.clone()),
        "a control of another tab in the same place is another target"
    );
    assert!(!harness
        .page
        .assist_pointer(&target, PointerOperation::PrimaryClick, (x, y)));
    assert_eq!(harness.told(), [], "the first tab is no longer shown");
}

#[test]
fn only_the_chosen_tab_is_told_the_pointer_is_assisted() {
    let mut harness = Harness::new();
    harness.told();
    harness.page.choose(1);
    assert_eq!(harness.told(), [], "nobody follows the pointer yet");
    harness.page.observe_pointer_assistance(true);
    assert_eq!(harness.told(), [(1, Told::Assistance(true))]);
    harness.page.choose(0);
    assert_eq!(
        harness.told(),
        [(1, Told::Assistance(false)), (0, Told::Assistance(true))]
    );
    harness.page.observe_pointer_assistance(false);
    assert_eq!(harness.told(), [(0, Told::Assistance(false))]);
}

#[test]
fn the_chosen_tab_sees_a_key_before_the_windows_commands() {
    let mut harness = Harness::new();
    harness.show("two");
    harness.told();
    let event = KeyEvent {
        time: 0,
        raw_code: 0,
        keysym: Keysym::space,
        utf8: None,
    };
    let mut key = Key {
        event: &event,
        modifiers: Default::default(),
        seat: Default::default(),
        repeat: false,
        command: None,
    };
    assert!(
        !harness.page.key_before_commands(&mut harness.input, &key),
        "a key the tab leaves alone goes on to the commands"
    );
    assert_eq!(
        harness.told(),
        [
            (0, Told::Focus(false)),
            (1, Told::Focus(true)),
            (1, Told::BeforeCommands(Keysym::space)),
        ]
    );
    key.repeat = true;
    assert!(harness.page.key_before_commands(&mut harness.input, &key));
    assert_eq!(harness.told(), [(1, Told::BeforeCommands(Keysym::space))]);
}
