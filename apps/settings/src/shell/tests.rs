//! The window around its pages, without a compositor: what typing into the
//! search, pressing the sidebar, the keyboard's shortcuts and the pointer do
//! to which page is open and where input goes.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::{Clipboard, Input};
use seeddesk_app_widgets::split_pane::{self, Kept, Memory, Orientation, Sizes, SplitPane};
use seeddesk_app_window::shell::test::CTRL;
use seeddesk_settings_ui::test_support::{
    left_press, left_release, pointer_motion, rect_centre, AppearanceGuard, Frame,
};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::PointerEventKind;

use super::layout::{self, Line, Target};
use super::search::Hit;
include!("style_gallery.rs");
use super::{Focus, Shell};
use crate::activation::Show;
use crate::page::{Page, PageId};

#[derive(Clone, Debug, PartialEq)]
enum Told {
    Size(i32, i32),
    Key(Keysym),
    Focus(bool),
    Moved(f64, f64),
    Pressed(f64, f64),
    Released(f64, f64),
    Left,
    Shown(String, Option<String>),
    KeyboardRemoved,
    Command(u32),
}

type Log = Rc<RefCell<Vec<(PageId, Told)>>>;
type VisibilityLog = Rc<RefCell<Vec<(PageId, bool)>>>;

struct Fake {
    id: PageId,
    log: Log,
    visibility: VisibilityLog,
    initialized: bool,
    divider: SplitPane,
    shortcuts: bool,
    revealed: Vec<String>,
    /// Whether the page answers its inventory with nothing at all, as a
    /// form does whose layout no probe reached.
    silent: bool,
}

impl Fake {
    fn opened(id: PageId, log: &Log, visibility: &VisibilityLog) -> Box<dyn Page> {
        Box::new(Self {
            id,
            log: log.clone(),
            visibility: visibility.clone(),
            initialized: false,
            shortcuts: false,
            revealed: Vec::new(),
            silent: false,
            divider: SplitPane::new("fake", Orientation::SideBySide, Kept::First, || {
                Sizes::new(100, 40, 40)
            }),
        })
    }

    fn tell(&self, told: Told) {
        self.log.borrow_mut().push((self.id, told));
    }
}

impl Page for Fake {
    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::{
            commands::{Command, Shortcut, Table},
            keys::Key,
        };
        if !self.shortcuts {
            return Table::new(std::iter::empty());
        }
        Table::new([
            Command::new(1, "Refresh", Common::Open)
                .shortcut(Shortcut::letter('r'))
                .shortcut(Shortcut::letter('r').ctrl())
                .shortcut(Shortcut::function(5)),
            Command::new(2, "Page letter", Common::Open)
                .shortcut(Shortcut::letter('h'))
                .enabled(false),
            Command::new(3, "Device", Common::Open)
                .shortcut(Shortcut::letter('m'))
                .shortcut(Shortcut::letter('1'))
                .shortcut(Shortcut::named(Key::Delete)),
            Command::new(4, "Page movement", Common::Open)
                .shortcut(Shortcut::named(Key::Up).any_modifiers())
                .shortcut(Shortcut::named(Key::Left))
                .shortcut(Shortcut::named(Key::PageDown))
                .shortcut(Shortcut::named(Key::Escape))
                .shortcut(Shortcut::named(Key::Enter)),
        ])
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.tell(Told::Command(action));
        true
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.initialized = true;
        self.tell(Told::Size(width, height));
    }
    fn set_scale(&mut self, _: i32) {}
    fn poll(&mut self, _: Option<&mut Input>, _: Instant) -> bool {
        false
    }
    fn paint(&mut self, _: &mut Canvas) {}
    fn key_before_commands(
        &mut self,
        _: &mut Input,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        self.shortcuts && key.repeat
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
    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        vec![&mut self.divider]
    }
    fn remember_dividers(&mut self, memory: &Memory) {
        self.divider = self.divider.clone().remembered_in(memory);
    }
    fn show(&mut self, ask: &Show) -> bool {
        self.tell(Told::Shown(ask.section.clone(), ask.device.clone()));
        true
    }
    fn reveal(&mut self, setting: &str) -> bool {
        self.revealed.push(setting.into());
        true
    }
    fn keyboard_removed(&mut self) -> bool {
        self.tell(Told::KeyboardRemoved);
        true
    }
    fn shown(&mut self, shown: bool) {
        assert!(
            self.initialized,
            "a page must receive its box before it is shown"
        );
        self.visibility.borrow_mut().push((self.id, shown));
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "build_id": "test",
            "nodes": [{
                "label": "Fake control",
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
    fn inventory(&mut self, _: u32) -> Option<serde_json::Value> {
        if self.silent {
            return None;
        }
        // The Appearance page states its window state on its own root, as a
        // window of its own would; the others state none.
        let state = (self.id == PageId::Appearance).then(|| {
            serde_json::json!({"kind": "scope", "complete": true, "modal": null,
                               "work": {"identity": "3", "state": "pending"}})
        });
        let mut root = serde_json::json!(
                {"label": "Fake page", "role": "page", "parent": null,
                 "interaction": {"interactive": false, "enabled": false, "supports_press": false},
                 "sources": [],
                 "region": {"spans": [{"rectangle": {"x": 0, "y": 0, "width": 10240, "height": 10240}, "coverage": 255}]}});
        if let Some(state) = state {
            root["value"] = state;
        }
        Some(serde_json::json!({
            "build_id": "test",
            "nodes_total": 2,
            "nodes_complete": true,
            "nodes": [
                root,
                // Named as the Time page's form names its zone search.
                {"label": "Fake control", "role": "button", "parent": 0, "control_id": "search",
                 "interaction": {"interactive": true, "enabled": true, "supports_press": true},
                 "sources": [],
                 "region": {"spans": [{"rectangle": {"x": 1024, "y": 1024, "width": 2048, "height": 2048}, "coverage": 255}]}}
            ]
        }))
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Window {
    shell: Shell,
    input: Input,
    log: Log,
    visibility: VisibilityLog,
}

impl Window {
    fn new() -> Self {
        let mut shell = Shell::new(Text::new().unwrap());
        shell.resized(1200, 760);
        let log: Log = Rc::default();
        let mut window = Self {
            shell,
            input: Input::new(Clipboard::default()),
            log,
            visibility: Rc::default(),
        };
        let log = window.log.clone();
        let visibility = window.visibility.clone();
        let mut open = |id| Fake::opened(id, &log, &visibility);
        window.shell.ensure_open(&mut window.input, &mut open);
        window.shell.keyboard_entered(&mut window.input, true);
        window
    }

    fn opener(&self) -> impl FnMut(PageId) -> Box<dyn Page> {
        let log = self.log.clone();
        let visibility = self.visibility.clone();
        move |id| Fake::opened(id, &log, &visibility)
    }

    fn fake(&mut self, id: PageId) -> &mut Fake {
        self.shell.page_mut::<Fake>(id).expect("the page is open")
    }

    fn key(&mut self, keysym: Keysym, utf8: Option<&str>, modifiers: Modifiers) -> bool {
        self.key_repeat(keysym, utf8, modifiers, false)
    }

    fn key_repeat(
        &mut self,
        keysym: Keysym,
        utf8: Option<&str>,
        modifiers: Modifiers,
        repeat: bool,
    ) -> bool {
        let mut open = self.opener();
        let event = KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: utf8.map(str::to_owned),
        };
        self.shell
            .key(&mut self.input, &event, modifiers, repeat, &mut open)
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let keysym = Keysym::from_char(character);
            self.key(keysym, Some(&character.to_string()), Modifiers::default());
        }
    }

    fn pointer(&mut self, kind: PointerEventKind, x: f64, y: f64) -> bool {
        let mut open = self.opener();
        self.shell
            .pointer(&mut self.input, &kind, (x, y), &mut open)
    }

    fn click(&mut self, x: f64, y: f64) {
        self.pointer(pointer_motion(0), x, y);
        self.pointer(left_press(0), x, y);
        self.pointer(left_release(0), x, y);
    }

    fn click_target(&mut self, target: Target) {
        let (x, y) =
            rect_centre(layout::area_of(&self.shell, target).expect("the target is laid out"));
        self.click(x, y);
    }

    fn show(&mut self, section: &str, device: Option<&str>) -> bool {
        let mut open = self.opener();
        let ask = Show {
            section: section.to_owned(),
            device: device.map(str::to_owned),
        };
        self.shell.show(&ask, &mut self.input, &mut open)
    }

    fn told(&self) -> Vec<(PageId, Told)> {
        self.log.borrow().clone()
    }

    fn forget(&self) {
        self.log.borrow_mut().clear();
    }
}

#[test]
fn the_first_page_opens_at_the_size_of_its_box() {
    let window = Window::new();
    let area = layout::page(&window.shell);
    assert_eq!(window.shell.selected, PageId::Appearance);
    assert!(window
        .told()
        .contains(&(PageId::Appearance, Told::Size(area.width, area.height))));
    assert!(
        area.x > layout::sidebar(&window.shell).right(),
        "the page's box starts past the sidebar and its divider"
    );
}

#[test]
fn every_page_is_listed_once_under_its_heading() {
    let window = Window::new();
    let lines = layout::lines(&window.shell);
    for page in PageId::ALL {
        assert_eq!(
            lines
                .iter()
                .filter(|line| **line == Line::Page(page))
                .count(),
            1,
            "{page:?}"
        );
    }
    assert!(matches!(lines[0], Line::Heading(_)));
}

#[test]
fn a_page_opened_while_the_search_has_the_keyboard_is_told_it_has_not() {
    let window = Window::new();
    assert!(window
        .told()
        .contains(&(PageId::Appearance, Told::Focus(false))));
}

#[test]
fn pages_are_shown_after_initialization_and_hidden_only_when_selection_changes() {
    let mut window = Window::new();
    assert_eq!(*window.visibility.borrow(), [(PageId::Appearance, true)]);
    let mut open = window.opener();
    window.shell.ensure_open(&mut window.input, &mut open);
    assert_eq!(*window.visibility.borrow(), [(PageId::Appearance, true)]);

    window.shell.focus_on(Focus::Page, &mut window.input);
    window.shell.keyboard_entered(&mut window.input, false);
    window.shell.keyboard_entered(&mut window.input, true);
    window.shell.focus_on(Focus::Search, &mut window.input);
    assert_eq!(*window.visibility.borrow(), [(PageId::Appearance, true)]);

    assert!(window
        .shell
        .select(PageId::Network, &mut window.input, &mut open));
    let first_selection = window.visibility.borrow().clone();
    assert!(!window
        .shell
        .select(PageId::Network, &mut window.input, &mut open));
    assert_eq!(*window.visibility.borrow(), first_selection);
    assert!(window
        .shell
        .select(PageId::Appearance, &mut window.input, &mut open));

    // Consecutive true announcements are permitted; dedup checks hide-before-show order.
    let mut lifecycle = window.visibility.borrow().clone();
    lifecycle.dedup();
    assert_eq!(
        lifecycle,
        [
            (PageId::Appearance, true),
            (PageId::Appearance, false),
            (PageId::Network, true),
            (PageId::Network, false),
            (PageId::Appearance, true),
        ]
    );
    assert_eq!(
        window
            .told()
            .iter()
            .filter(|(id, told)| { *id == PageId::Appearance && matches!(told, Told::Size(..)) })
            .count(),
        1,
        "returning to an initialized page must keep it instead of reopening it"
    );
}

#[test]
fn the_window_opens_with_the_keyboard_in_the_search_and_tab_hands_it_to_the_page() {
    let mut window = Window::new();
    assert_eq!(window.shell.focus, Focus::Search);
    window.forget();
    window.key(Keysym::Tab, None, Modifiers::default());
    assert_eq!(window.shell.focus, Focus::Page);
    assert_eq!(window.told(), vec![(PageId::Appearance, Told::Focus(true))]);
}

#[test]
fn pressing_a_page_in_the_sidebar_opens_it_and_hands_it_the_keyboard() {
    let mut window = Window::new();
    window.key(Keysym::Tab, None, Modifiers::default());
    window.forget();
    window.click_target(Target::Page(PageId::Language));
    assert_eq!(window.shell.selected, PageId::Language);
    assert_eq!(window.shell.focus, Focus::Page);
    let told = window.told();
    assert!(told.contains(&(PageId::Appearance, Told::Focus(false))));
    assert!(told.contains(&(PageId::Language, Told::Focus(true))));
    window.forget();
    window.click_target(Target::Page(PageId::Appearance));
    assert!(!window
        .told()
        .iter()
        .any(|(page, told)| *page == PageId::Appearance && matches!(told, Told::Size(..))));
}

#[test]
fn typing_in_the_search_lists_matching_settings_and_enter_opens_the_first() {
    let mut window = Window::new();
    assert!(window.key(Keysym::f, Some("f"), CTRL));
    assert_eq!(window.shell.focus, Focus::Search);
    window.type_text("wallpaper");
    assert_eq!(window.shell.search.text(), "wallpaper");
    assert!(window.shell.searching());
    assert!(window
        .shell
        .hits
        .contains(&Hit::Setting(PageId::Appearance, "Wallpaper")));
    assert_eq!(window.shell.highlighted, Some(0));
    assert!(layout::area_of(&window.shell, Target::Page(PageId::Sound)).is_none());
    window.key(Keysym::Down, None, Modifiers::default());
    window.key(Keysym::Return, None, Modifiers::default());
    assert_eq!(window.shell.selected, PageId::Appearance);
    assert_eq!(window.shell.focus, Focus::Page);
}

#[test]
fn a_result_for_another_page_opens_that_page_when_pressed() {
    let mut window = Window::new();
    window.key(Keysym::f, Some("f"), CTRL);
    window.type_text("mute");
    let index = window
        .shell
        .hits
        .iter()
        .position(|hit| *hit == Hit::Setting(PageId::Sound, "Mute"))
        .expect("Mute is a sound setting");
    window.click_target(Target::Hit(window.shell.hits[index]));
    assert_eq!(window.shell.selected, PageId::Sound);
    assert_eq!(window.shell.focus, Focus::Page);
}

#[test]
fn escape_clears_the_search_and_then_returns_the_keyboard_to_the_page() {
    let mut window = Window::new();
    window.key(Keysym::f, Some("f"), CTRL);
    window.type_text("time");
    assert!(window.shell.searching());
    window.key(Keysym::Escape, None, Modifiers::default());
    assert!(!window.shell.searching());
    assert_eq!(window.shell.focus, Focus::Search);
    window.key(Keysym::Escape, None, Modifiers::default());
    assert_eq!(window.shell.focus, Focus::Page);
}

#[test]
fn keys_go_to_the_page_unless_the_search_has_them() {
    let mut window = Window::new();
    window.key(Keysym::Tab, None, Modifiers::default());
    window.forget();
    window.key(Keysym::Down, None, Modifiers::default());
    assert_eq!(
        window.told(),
        vec![(PageId::Appearance, Told::Key(Keysym::Down))]
    );
    window.key(Keysym::f, Some("f"), CTRL);
    window.forget();
    window.type_text("x");
    assert!(!window
        .told()
        .iter()
        .any(|(_, told)| matches!(told, Told::Key(_))));
}

#[test]
fn control_page_down_and_up_walk_the_pages_round_the_end() {
    let mut window = Window::new();
    window.key(Keysym::Page_Down, None, CTRL);
    assert_eq!(window.shell.selected, PageId::ALL[1]);
    window.key(Keysym::Page_Up, None, CTRL);
    window.key(Keysym::Page_Up, None, CTRL);
    assert_eq!(
        Some(&window.shell.selected),
        PageId::ALL.last(),
        "up from the first page is the last one"
    );
}

#[test]
fn the_page_is_told_in_its_own_coordinates_and_keeps_a_drag_until_release() {
    let mut window = Window::new();
    window.key(Keysym::Tab, None, Modifiers::default());
    let area = layout::page(&window.shell);
    let (x, y) = (f64::from(area.x + 30), f64::from(area.y + 40));
    window.forget();
    window.pointer(left_press(0), x, y);
    window.pointer(pointer_motion(0), 10.0, y);
    window.pointer(left_release(0), 10.0, y);
    let told = window.told();
    assert_eq!(told[0], (PageId::Appearance, Told::Pressed(30.0, 40.0)));
    assert!(told.contains(&(
        PageId::Appearance,
        Told::Moved(10.0 - f64::from(area.x), 40.0)
    )));
    assert!(told.contains(&(
        PageId::Appearance,
        Told::Released(10.0 - f64::from(area.x), 40.0)
    )));
    assert_eq!(told.last(), Some(&(PageId::Appearance, Told::Left)));
}

#[test]
fn moving_from_the_page_onto_the_sidebar_leaves_the_page() {
    let mut window = Window::new();
    let area = layout::page(&window.shell);
    window.pointer(
        pointer_motion(0),
        f64::from(area.x + 5),
        f64::from(area.y + 5),
    );
    assert_eq!(
        window.shell.hovered_button_state(),
        Some(ButtonState::Hovered)
    );
    window.forget();
    let row = layout::area_of(&window.shell, Target::Page(PageId::Time)).unwrap();
    window.pointer(
        pointer_motion(0),
        f64::from(row.x + 4),
        f64::from(row.y + 4),
    );
    assert_eq!(window.told(), vec![(PageId::Appearance, Told::Left)]);
    assert_eq!(window.shell.hovered, Some(Target::Page(PageId::Time)));
    assert_eq!(
        window.shell.hovered_button_state(),
        Some(ButtonState::Hovered)
    );
}

#[test]
fn point_at_the_page_answers_with_the_page_nodes_moved_into_the_window() {
    let mut window = Window::new();
    let area = layout::page(&window.shell);
    let (x, y) = (f64::from(area.x + 50), f64::from(area.y + 60));
    let answer = super::inspect::payload(&mut window.shell, x, y).expect("an answer");
    let nodes = answer["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["label"], "Settings window");
    assert_eq!(nodes[1]["label"], "Appearance page");
    let last = nodes.last().unwrap();
    assert_eq!(last["label"], "Fake control");
    let rectangle = &last["region"]["spans"][0]["rectangle"];
    assert_eq!(rectangle["x"], (i64::from(area.x) + 49) * 1024);
    assert_eq!(rectangle["y"], (i64::from(area.y) + 59) * 1024);
    let json = serde_json::to_string(&answer).unwrap();
    assert!(json.contains(seeddesk_app_drawing::package_file!("src/shell/layout.rs")));
}

#[test]
fn point_at_a_sidebar_row_names_it_and_where_it_is_handled() {
    let mut window = Window::new();
    // The sidebar scrolls; bring the row into view as choosing it would,
    // so the test points at it however many pages stand above it.
    window.shell.reveal(Target::Page(PageId::Bluetooth));
    let row = layout::area_of(&window.shell, Target::Page(PageId::Bluetooth)).unwrap();
    let answer = super::inspect::payload(
        &mut window.shell,
        f64::from(row.x + 3),
        f64::from(row.y + 3),
    )
    .unwrap();
    let nodes = answer["nodes"].as_array().unwrap();
    let last = nodes.last().unwrap();
    assert_eq!(last["label"], "Bluetooth");
    assert_eq!(last["interactive"], true);
    assert_eq!(last["role"], "tree-item");
    assert_eq!(
        last["sources"],
        serde_json::to_value(seeddesk_app_widgets::tree::SOURCES).unwrap()
    );
    assert!(super::inspect::payload(&mut window.shell, -1.0, 5.0).is_none());
}

#[test]
fn every_page_has_a_command_that_opens_it() {
    let mut window = Window::new();
    for id in PageId::ALL.into_iter().rev() {
        let mut open = window.opener();
        window
            .shell
            .run_table_command(&mut window.input, &mut open, 100 + id as u32);
        assert_eq!(window.shell.selected, id);
    }
}

#[test]
fn the_inventory_hangs_the_page_under_its_box_and_counts_everything() {
    let mut window = Window::new();
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    let page_box = nodes
        .iter()
        .position(|node| node["label"] == "Appearance page")
        .unwrap();
    let fake_page = nodes
        .iter()
        .position(|node| node["label"] == "Fake page")
        .unwrap();
    let fake_control = nodes
        .iter()
        .position(|node| node["label"] == "Fake control")
        .unwrap();
    assert_eq!(nodes[fake_page]["parent"], page_box);
    assert_eq!(nodes[fake_control]["parent"], fake_page);
    assert_eq!(inventory["nodes_total"], nodes.len());
    assert_eq!(inventory["nodes_complete"], true);
    let area = layout::page(&window.shell);
    assert_eq!(
        nodes[fake_control]["region"]["spans"][0]["rectangle"]["x"],
        (i64::from(area.x) + 1) * 1024
    );
    assert!(nodes
        .iter()
        .any(|node| node["control_id"] == "settings-search"));
    assert!(nodes
        .iter()
        .any(|node| node["control_id"] == "page-language"));
}

#[test]
fn an_open_page_that_answers_nothing_leaves_the_window_counted_as_unknown() {
    // The compositor refuses a whole inventory whose count contradicts its
    // completeness, which took the window's own controls with it too.
    let mut window = Window::new();
    window.fake(PageId::Appearance).silent = true;
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["control_id"], "settings-window");
    assert!(nodes
        .iter()
        .any(|node| node["control_id"] == "settings-search"));
    assert_eq!(inventory["nodes_complete"], false);
    assert_eq!(inventory["nodes_total"], serde_json::Value::Null);
}

#[test]
fn the_window_root_states_the_window_state_of_the_page_it_shows() {
    // The compositor reads a modal and foreground work only from the root of
    // a window, and refuses a whole inventory that states them anywhere else.
    let mut window = Window::new();
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["role"], "window");
    assert_eq!(nodes[0]["parent"], serde_json::Value::Null);
    assert_eq!(nodes[0]["control_id"], "settings-window");
    assert_eq!(nodes[0]["value"]["kind"], "scope");
    assert_eq!(nodes[0]["value"]["work"]["identity"], "3");
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node["value"]["kind"] == "scope")
            .count(),
        1,
        "the page's root still states it too: {nodes:?}"
    );

    assert!(window.show("network", None));
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["control_id"], "settings-window");
    assert!(nodes
        .iter()
        .all(|node| node.get("value").is_none() || node["value"]["kind"] != "scope"));
}

#[test]
fn only_a_text_field_with_a_stable_identity_states_its_text() {
    // The compositor refuses a whole inventory with text on anything else.
    let mut window = Window::new();
    window.type_text("wallp");
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    let search = nodes
        .iter()
        .find(|node| node["control_id"] == "settings-search")
        .unwrap();
    assert_eq!(search["role"], "text-field");
    assert_eq!(search["value"]["text"], "wallp");
    assert_eq!(
        search["value"]["selection"],
        serde_json::json!({"anchor": 5, "cursor": 5})
    );
    for node in nodes {
        if node["value"]["kind"] == "text" {
            assert_eq!(node["role"], "text-field", "{node}");
            assert!(node["control_id"].is_string(), "{node}");
        }
    }
}

#[test]
fn the_window_names_its_own_controls_apart_from_whatever_a_page_names_its() {
    // The compositor refuses a whole inventory that names two controls alike.
    let mut window = Window::new();
    window.type_text("wallp");
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let identities = inventory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["control_id"].as_str())
        .collect::<Vec<_>>();
    assert!(identities.contains(&"search"), "{identities:?}");
    let mut unique = identities.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), identities.len(), "{identities:?}");
}

fn every_control_is_the_one_pointed_at(window: &mut Window) -> usize {
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let nodes = inventory["nodes"].as_array().unwrap();
    let mut checked = 0;
    for node in nodes {
        if node["interaction"]["interactive"] != true || node["sources"].as_array().is_none() {
            continue;
        }
        let Some(id) = node["control_id"].as_str() else {
            continue;
        };
        if !id.starts_with("settings-") && !id.starts_with("page-") && !id.starts_with("result-") {
            continue;
        }
        let span = &node["region"]["spans"][0]["rectangle"];
        let middle = |at: &str, across: &str| {
            (span[at].as_f64().unwrap() + span[across].as_f64().unwrap() / 2.0) / 1024.0
        };
        let pointed = super::inspect::payload(
            &mut window.shell,
            middle("x", "width"),
            middle("y", "height"),
        )
        .unwrap();
        let leaf = pointed["nodes"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(leaf["interactive"], true, "{id}: {leaf}");
        for key in ["label", "role", "sources", "region"] {
            assert_eq!(leaf[key], node[key], "{id} disagrees on its {key}");
        }
        checked += 1;
    }
    checked
}

#[test]
fn the_control_pointed_at_is_the_one_the_inventory_names() {
    // A harness reads a control from the inventory, points at it and is told
    // what is under the pointer, and presses only when it is the same one.
    let mut window = Window::new();
    assert!(every_control_is_the_one_pointed_at(&mut window) > 2);
    window.type_text("e");
    assert!(every_control_is_the_one_pointed_at(&mut window) > 2);
}

#[test]
fn a_bounded_inventory_says_it_is_incomplete() {
    let mut window = Window::new();
    let inventory = super::inspect::inventory(&mut window.shell, 5).unwrap();
    assert_eq!(inventory["nodes"].as_array().unwrap().len(), 5);
    assert_eq!(inventory["nodes_complete"], false);
}

#[test]
fn a_long_list_of_results_scrolls_and_keeps_the_highlight_in_view() {
    let mut window = Window::new();
    window.shell.resized(1000, 420);
    window.key(Keysym::f, Some("f"), CTRL);
    window.type_text("e");
    assert!(layout::extent(&window.shell).scrolls());
    for _ in 0..window.shell.hits.len() {
        window.key(Keysym::Down, None, Modifiers::default());
    }
    let last = window.shell.hits.len() - 1;
    assert_eq!(window.shell.highlighted, Some(last));
    let area = layout::area_of(&window.shell, Target::Hit(window.shell.hits[last])).unwrap();
    assert!(area.bottom() <= layout::list(&window.shell).bottom());
}

#[test]
fn the_smallest_window_still_gives_every_page_the_box_it_was_designed_for() {
    let mut window = Window::new();
    let (width, height) = layout::minimum_window();
    let smallest = |window: &mut Window| {
        window.shell.resized(
            i32::try_from(width).unwrap(),
            i32::try_from(height).unwrap(),
        );
        let area = layout::page(&window.shell);
        assert!(area.width >= layout::PAGE_MINIMUM.0, "{area:?}");
        assert!(area.height >= layout::PAGE_MINIMUM.1, "{area:?}");
    };
    smallest(&mut window);

    // However wide the person made the sidebar, a window this small gives
    // the page its box first, and the sidebar is as narrow as it may be made.
    window.shell.resized(1600, 900);
    window.key(Keysym::F8, None, Modifiers::default());
    window.key(Keysym::End, None, Modifiers::default());
    window.key(Keysym::Return, None, Modifiers::default());
    assert!(layout::sidebar(&window.shell).width > 300);
    smallest(&mut window);
    assert_eq!(
        layout::sidebar(&window.shell).width,
        layout::sidebar_sizes().least
    );
}

#[test]
fn the_sidebar_scrollbar_follows_a_held_thumb_and_jumps_to_a_pressed_track() {
    let mut window = Window::new();
    window.shell.resized(1000, 420);
    window.key(Keysym::f, Some("f"), CTRL);
    window.type_text("e");
    let bar = layout::scrollbar(&window.shell);
    assert!(bar.is_shown(), "a long list has a scrollbar");
    let x = f64::from(bar.thumb.x + bar.thumb.width / 2);
    let grip = f64::from(bar.thumb.y + 2);
    window.pointer(left_press(0), x, grip);
    assert_eq!(
        window.shell.sidebar.offset(),
        0,
        "taking hold moves nothing"
    );
    window.pointer(pointer_motion(0), x, grip + 40.0);
    let dragged = window.shell.sidebar.offset();
    assert!(dragged > 0, "the thumb follows the pointer");
    window.pointer(pointer_motion(0), 900.0, 5000.0);
    assert_eq!(
        window.shell.sidebar.offset(),
        layout::extent(&window.shell).furthest()
    );
    window.pointer(left_release(0), 900.0, 5000.0);
    let bar = layout::scrollbar(&window.shell);
    let top = f64::from(bar.track.y + 1);
    window.pointer(left_press(0), x, top);
    assert_eq!(window.shell.sidebar.offset(), 0);
    assert_eq!(window.shell.hovered_button_state(), None);
}

#[track_caller]
fn verify_page_icons(
    window: &mut Window,
    kind: &str,
    mut draw_expected: impl FnMut(
        &mut Canvas<'_>,
        &seeddesk_app_widgets::tree::Layout<super::Navigation>,
        &seeddesk_app_widgets::tree::Placed<super::Navigation>,
        &crate::page::Entry,
        bool,
    ) -> u32,
) {
    for scale in [1, 2] {
        for entry in &crate::page::CATALOG {
            // The catalog may exceed the viewport. Scroll each actual row
            // into view before checking all of its artwork pixels.
            window.shell.reveal(Target::Page(entry.id));
            let shell = &window.shell;
            let layout = layout::tree_layout(shell);
            let (width, height) = (shell.width * scale, shell.height * scale);
            let frame = Frame::render(width, height, scale, |canvas| {
                super::paint::frame(canvas, shell);
            });
            if entry.id == crate::page::CATALOG[0].id {
                frame.keep(seeddesk_app_media::frame_png::keep);
            }
            let row = layout
                .rows
                .iter()
                .find(|r| r.id == super::Navigation::Page(entry.id))
                .unwrap();
            let chosen = entry.id == shell.selected;
            let mut face = 0;
            let reference = Frame::render(width, height, scale, |canvas| {
                face = draw_expected(canvas, &layout, row, entry, chosen);
            });
            let mut painted = false;
            for y in row.icon.y * scale..row.icon.bottom() * scale {
                for x in row.icon.x * scale..row.icon.right() * scale {
                    let at = ((y * width + x) * 4) as usize;
                    assert_eq!(
                        &frame.bytes[at..at + 4],
                        &reference.bytes[at..at + 4],
                        "{} at {x},{y}",
                        entry.title
                    );
                    painted |= frame.bytes[at..at + 4] != face.to_le_bytes();
                }
            }
            assert!(painted, "{} drew no {kind}", entry.title);
        }
    }
}

/// The window's own chrome — the sidebar with its grouped pages, and the same
/// sidebar answering a search — which are also the frames to look at when
/// `SEEDDESK_APP_FRAME_DIR` asks for pictures:
///
/// ```sh
/// SEEDDESK_APP_FRAME_DIR=.artifacts/frames/settings make -C apps/settings unit
/// ```
#[test]
fn every_page_keeps_its_artwork_before_its_navigation_label() {
    let mut window = Window::new();
    verify_page_icons(
        &mut window,
        "artwork",
        |canvas, layout, row, entry, chosen| {
            assert!(!row.icon.is_empty(), "{} has no icon box", entry.title);
            assert_eq!(row.icon.intersect(layout.view), row.icon);
            assert!(row.label.x > row.icon.right());
            let expected = seeddesk_app_media::picture::Picture::new(
                64,
                64,
                entry
                    .icon
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from_le_bytes(*p))
                    .collect(),
            )
            .unwrap();
            let face = if chosen {
                seeddesk_app_widgets::tree::Style::default().chosen
            } else {
                crate::theme::role_sidebar()
            };
            canvas.fill(row.icon, face);
            canvas.picture(row.icon, &expected);
            face
        },
    );
}

#[test]
fn every_page_shows_its_mark_where_a_theme_asks_for_marks() {
    use seeddesk_ui::appearance::theme::{IconCorners, PagePictures, Published, Theme};
    let mut theme = Theme::original();
    theme.icons.page_pictures = PagePictures::Marks;
    theme.icons.stroke = 1.3;
    theme.icons.corners = IconCorners::Cut;
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme,
    }));
    let _restore = AppearanceGuard::adopt(snapshot);
    let mut window = Window::new();
    verify_page_icons(&mut window, "mark", |canvas, _, row, entry, chosen| {
        let style = seeddesk_app_widgets::tree::Style::default();
        let (face, ink) = if chosen {
            (style.chosen, style.chosen_text)
        } else {
            (crate::theme::role_sidebar(), style.text)
        };
        canvas.fill(row.icon, face);
        seeddesk_app_drawing::icon::draw_member(canvas, row.icon, entry.id.mark(), ink);
        face
    });
}

#[test]
fn no_two_pages_show_the_same_icon_under_any_theme() {
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_ui::appearance::theme::{self, Published, SHIPPED};
    // Pages that may show the same icon, each with the reason they may.
    // None do: every page has artwork and a mark of its own.
    const MAY_SHARE: &[(PageId, PageId, &str)] = &[];
    let icons = super::paint::Icons::new();
    for shipped in SHIPPED {
        for contrast in [false, true] {
            let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
            snapshot.preferences.high_contrast = contrast;
            snapshot.theme = Some(std::sync::Arc::new(Published {
                accent: snapshot.preferences.accent,
                theme: theme::named(shipped.name).expect("a shipped theme parses"),
            }));
            let _restore = AppearanceGuard::adopt(snapshot);
            let side = seeddesk_ui::appearance::metric(24);
            let ink = seeddesk_app_widgets::tree::Style::default().text;
            let drawn: Vec<(PageId, Vec<u8>)> = crate::page::CATALOG
                .iter()
                .map(|entry| {
                    let frame = Frame::render(side, side, 1, |canvas| {
                        seeddesk_app_drawing::icon::draw_artwork(
                            canvas,
                            Rect::new(0, 0, side, side),
                            icons.of(entry.id).expect("every page has artwork"),
                            entry.id.mark(),
                            ink,
                        );
                    });
                    (entry.id, frame.bytes)
                })
                .collect();
            for (index, (first, first_pixels)) in drawn.iter().enumerate() {
                for (second, second_pixels) in &drawn[index + 1..] {
                    let pair = (*first, *second);
                    if MAY_SHARE
                        .iter()
                        .any(|(a, b, _)| pair == (*a, *b) || pair == (*b, *a))
                    {
                        continue;
                    }
                    assert_ne!(
                        first_pixels, second_pixels,
                        "{first:?} and {second:?} show the same icon under {} with high contrast {}",
                        shipped.name,
                        if contrast { "on" } else { "off" },
                    );
                }
            }
        }
    }
}

#[test]
fn the_page_list_and_a_search_paint_every_pixel_of_the_window_chrome() {
    let mut window = Window::new();
    let paint = |shell: &Shell| {
        crate::test_support::keep_rendered(shell.width, shell.height, 1, |canvas| {
            super::paint::frame(canvas, shell);
            super::paint::divider(canvas, shell);
        })
    };
    paint(&window.shell).assert_opaque();
    window.type_text("mouse");
    assert!(window.shell.searching());
    paint(&window.shell).assert_opaque();
}

#[test]
fn an_ask_from_the_desktop_shows_its_page_and_hands_it_the_keyboard_and_the_ask() {
    let mut window = Window::new();
    window.type_text("wallp");
    assert!(window.shell.searching());
    window.forget();
    assert!(window.show("inputs", Some("alsa_input.usb-Mic")));
    assert_eq!(window.shell.selected, PageId::Sound);
    assert!(
        !window.shell.searching(),
        "the half typed search stayed over the page the desktop asked for"
    );
    assert_eq!(window.shell.focus, Focus::Page);
    let told = window.told();
    assert!(
        told.contains(&(PageId::Sound, Told::Focus(true))),
        "{told:?}"
    );
    assert_eq!(
        told.last(),
        Some(&(
            PageId::Sound,
            Told::Shown("inputs".into(), Some("alsa_input.usb-Mic".into()))
        )),
        "the page was not told which part of itself was asked for: {told:?}"
    );
}

#[test]
fn every_page_is_reached_by_the_section_the_desktop_names_it_by() {
    let mut window = Window::new();
    for entry in &crate::page::CATALOG {
        assert!(window.show(entry.section, None), "{}", entry.title);
        assert_eq!(window.shell.selected, entry.id, "{}", entry.title);
    }
}

#[test]
fn an_ask_naming_no_page_changes_nothing() {
    let mut window = Window::new();
    window.forget();
    assert!(!window.show("active", None));
    assert_eq!(window.shell.selected, PageId::Appearance);
    assert_eq!(window.shell.focus, Focus::Search);
    assert!(window.told().is_empty());
}

#[test]
fn a_keyboard_taken_away_is_told_to_every_opened_page() {
    let mut window = Window::new();
    window.show("keyboard", None);
    window.forget();
    window.shell.keyboard_removed();
    let told = window.told();
    assert!(
        told.contains(&(PageId::Appearance, Told::KeyboardRemoved)),
        "{told:?}"
    );
    assert!(
        told.contains(&(PageId::Keyboard, Told::KeyboardRemoved)),
        "{told:?}"
    );
}

#[test]
fn navigation_groups_collapse_expand_and_reveal_a_page_with_the_keyboard() {
    let mut window = Window::new();
    let personal = super::Navigation::Group(crate::page::Group::Personal);
    let before = window.shell.tree.rows().len();
    window.click_target(Target::Group(crate::page::Group::Personal));
    assert!(window.shell.tree.rows().len() < before);
    assert_eq!(window.shell.tree.selected(), Some(&personal));
    assert!(window.key(Keysym::Right, None, Modifiers::default()));
    assert_eq!(window.shell.tree.rows().len(), before);
    assert!(window.key(Keysym::Right, None, Modifiers::default()));
    assert_eq!(
        window.shell.tree.selected(),
        Some(&super::Navigation::Page(PageId::Appearance))
    );
    assert_eq!(window.shell.selected, PageId::Appearance);
    let mut open = window.opener();
    window
        .shell
        .select(PageId::Startup, &mut window.input, &mut open);
    assert_eq!(
        window.shell.tree.selected(),
        Some(&super::Navigation::Page(PageId::Startup))
    );
}

#[test]
fn tree_rows_follow_a_text_size_change_without_reopening_groups() {
    use seeddesk_ui::appearance::{self, TextSize};
    let _restore = AppearanceGuard::capture();
    let mut window = Window::new();
    window.click_target(Target::Group(crate::page::Group::Personal));
    let selected = window.shell.tree.selected().cloned();
    let count = window.shell.tree.rows().len();
    for size in TextSize::CHECKED {
        let mut snapshot = appearance::current();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        window.shell.appearance_changed();
        assert_eq!(window.shell.tree.rows().len(), count);
        assert_eq!(window.shell.tree.selected().cloned(), selected);
        for row in layout::tree_layout(&window.shell).rows {
            assert_eq!(
                row.area.height,
                appearance::metric(if row.depth == 0 { 30 } else { 38 })
            );
        }
    }
}

#[test]
fn dragging_the_sidebar_divider_resizes_the_page_and_tells_it_so() {
    let mut window = Window::new();
    let before = layout::page(&window.shell);
    let split = layout::split(&window.shell);
    let (x, y) = (f64::from(split.divider.x), f64::from(split.grip.centre_y()));
    window.pointer(pointer_motion(0), x, y);
    assert_eq!(window.shell.cursor(), CursorShape::ColumnResize);
    window.forget();
    let drag = |window: &mut Window, to_x: f64, time: u32| {
        let start_x = f64::from(layout::split(&window.shell).divider.x);
        window.pointer(left_press(time), start_x, y);
        window.pointer(pointer_motion(time + 10), to_x, y);
        window.pointer(left_release(0), to_x, y);
    };
    drag(&mut window, x + 60.0, 10);
    assert_eq!(layout::sidebar(&window.shell).width, split.first.width + 60);
    let after = layout::page(&window.shell);
    assert_eq!(after.x, before.x + 60);
    assert_eq!(after.width, before.width - 60);
    let told = window.told();
    assert!(
        told.contains(&(PageId::Appearance, Told::Size(after.width, after.height))),
        "the page was not told its new box: {told:?}"
    );
    assert!(
        !told
            .iter()
            .any(|(_, told)| matches!(told, Told::Pressed(..) | Told::Released(..))),
        "the page read the divider's drag: {told:?}"
    );

    drag(&mut window, 5_000.0, 1_000);
    assert_eq!(
        layout::page(&window.shell).width,
        layout::PAGE_MINIMUM.0,
        "the page keeps the box it was designed for"
    );

    drag(&mut window, -500.0, 2_000);
    assert_eq!(
        layout::sidebar(&window.shell).width,
        layout::sidebar_sizes().least
    );
}

fn replace_query(window: &mut Window, text: &str) {
    window.key(Keysym::a, Some("a"), CTRL);
    if text.is_empty() {
        window.key(Keysym::BackSpace, None, Modifiers::default());
    } else {
        window.type_text(text);
    }
}

#[test]
fn held_search_results_keep_their_identity_and_apply_only_the_newest_query_after_release() {
    for (next, release_on_row, enter) in [
        ("mouse", true, false),
        ("mouse", false, false),
        ("mouse", true, true),
        ("mouse", false, true),
        ("", true, false),
    ] {
        let mut window = Window::new();
        window.type_text("sound");
        let hit = Hit::Page(PageId::Sound);
        let area = layout::area_of(&window.shell, Target::Hit(hit)).unwrap();
        let (x, y) = (f64::from(area.x + 3), f64::from(area.centre_y()));
        let before = layout::lines(&window.shell);
        window.pointer(left_press(0), x, y);
        replace_query(&mut window, "keyboard");
        replace_query(&mut window, next);
        assert_eq!(window.shell.search.text(), next);
        assert_eq!(layout::lines(&window.shell), before);
        assert_eq!(window.shell.sidebar.offset(), 0);
        if enter {
            window.key(Keysym::Return, None, Modifiers::default());
            assert_eq!(window.shell.selected, PageId::Appearance);
        }
        window.pointer(left_release(0), if release_on_row { x } else { -1.0 }, y);
        let wanted = if release_on_row {
            PageId::Sound
        } else if enter {
            super::search::hits(next)[0].page()
        } else {
            PageId::Appearance
        };
        assert_eq!(window.shell.selected, wanted);
        assert_eq!(window.shell.hits, super::search::hits(next));
        assert_eq!(window.shell.searching(), !next.is_empty());
    }
}

#[test]
fn search_cancellation_releases_pending_results_and_hover_never_delays_typing() {
    let mut window = Window::new();
    window.type_text("sound mute");
    let hit = Hit::Setting(PageId::Sound, "Mute");
    let area = layout::area_of(&window.shell, Target::Hit(hit)).unwrap();
    let (x, y) = (f64::from(area.x + 3), f64::from(area.centre_y()));
    window.pointer(left_press(0), x, y);
    replace_query(&mut window, "mouse");
    window.pointer(PointerEventKind::Leave { serial: 0 }, x, y);
    assert_eq!(window.shell.hits, super::search::hits("mouse"));
    window.pointer(left_release(0), x, y);
    assert_eq!(window.shell.selected, PageId::Appearance);
    window.pointer(pointer_motion(0), x, y);
    replace_query(&mut window, "keyboard");
    assert_eq!(window.shell.hits[0], Hit::Page(PageId::Keyboard));
}

#[test]
fn a_held_tree_or_result_row_keeps_search_field_navigation() {
    for query in ["", "sound", "sound mute"] {
        for ctrl in [false, true] {
            let mut window = Window::new();
            window.type_text(query);
            let target = match query {
                "" => Target::Page(PageId::Sound),
                "sound" => Target::Hit(Hit::Page(PageId::Sound)),
                _ => Target::Hit(Hit::Setting(PageId::Sound, "Mute")),
            };
            let (x, y) = rect_centre(layout::area_of(&window.shell, target).unwrap());
            window.pointer(left_press(0), x, y);
            replace_query(&mut window, "mouse");
            let tree_before = window.shell.tree.selected().cloned();
            let highlighted = window.shell.highlighted;
            let lines = layout::lines(&window.shell);
            window.key(
                Keysym::Home,
                None,
                if ctrl { CTRL } else { Modifiers::default() },
            );
            window.type_text("x");
            assert_eq!(window.shell.search.text(), "xmouse");
            assert_eq!(window.shell.tree.selected().cloned(), tree_before);
            assert_eq!(window.shell.highlighted, highlighted);
            assert_eq!(layout::lines(&window.shell), lines);
            window.pointer(left_release(0), -1.0, y);
        }
    }
}

#[test]
fn enter_waits_for_fresh_results_while_a_tree_or_setting_row_is_pressed() {
    for setting in [false, true] {
        for release_on_row in [false, true] {
            let mut window = Window::new();
            let target = if setting {
                window.type_text("sound mute");
                Target::Hit(Hit::Setting(PageId::Sound, "Mute"))
            } else {
                Target::Page(PageId::Sound)
            };
            let (x, y) = rect_centre(layout::area_of(&window.shell, target).unwrap());
            window.pointer(left_press(0), x, y);
            replace_query(&mut window, "mouse");
            let tree_before = window.shell.tree.selected().cloned();
            let highlighted = window.shell.highlighted;
            window.key(Keysym::Down, None, Modifiers::default());
            window.key(Keysym::Up, None, Modifiers::default());
            assert_eq!(window.shell.tree.selected().cloned(), tree_before);
            assert_eq!(window.shell.highlighted, highlighted);
            window.key(Keysym::Return, None, Modifiers::default());
            assert_eq!(window.shell.selected, PageId::Appearance);
            window.pointer(left_release(0), if release_on_row { x } else { -1.0 }, y);
            assert_eq!(
                window.shell.selected,
                if release_on_row {
                    PageId::Sound
                } else {
                    super::search::hits("mouse")[0].page()
                }
            );
            assert!(!window.shell.enter_after_search);
            assert_eq!(window.shell.hits, super::search::hits("mouse"));
            if setting && release_on_row {
                assert_eq!(window.fake(PageId::Sound).revealed, ["Mute"]);
            }
        }
    }
}

#[test]
fn f8_hands_the_keys_to_the_sidebar_divider_and_then_to_the_pages() {
    let mut window = Window::new();
    let width = layout::sidebar(&window.shell).width;
    assert!(window.key(Keysym::F8, None, Modifiers::default()));
    assert!(window.shell.sidebar_split.has_keys());
    window.forget();
    assert!(window.key(Keysym::Right, None, Modifiers::default()));
    assert_eq!(
        layout::sidebar(&window.shell).width,
        width + seeddesk_ui::appearance::metric(8)
    );
    let area = layout::page(&window.shell);
    assert_eq!(
        window.told(),
        vec![(PageId::Appearance, Told::Size(area.width, area.height))],
        "the page is told its new box, and nothing of the key"
    );
    assert!(window.key(Keysym::Escape, None, Modifiers::default()));
    assert!(!window.shell.sidebar_split.has_keys());
    assert_eq!(layout::sidebar(&window.shell).width, width);
    assert_eq!(window.shell.focus, Focus::Search);

    window.key(Keysym::F8, None, Modifiers::default());
    assert!(window.shell.sidebar_split.has_keys());
    window.key(Keysym::F8, None, Modifiers::default());
    assert!(!window.shell.sidebar_split.has_keys());
    assert!(window.fake(PageId::Appearance).divider.has_keys());
    assert_eq!(
        window.shell.focus,
        Focus::Page,
        "the keyboard came to the page with its divider"
    );
    window.key(Keysym::F8, None, Modifiers::default());
    assert!(!window.fake(PageId::Appearance).divider.has_keys());
    assert!(!window.shell.sidebar_split.has_keys());

    window.key(Keysym::F8, None, Modifiers::default());
    window.forget();
    window.key(Keysym::a, Some("a"), Modifiers::default());
    assert!(!window.shell.sidebar_split.has_keys());
    assert_eq!(
        window.told(),
        vec![(PageId::Appearance, Told::Key(Keysym::a))]
    );
}

#[test]
fn sidebar_divider_keys_take_precedence_over_page_shortcuts() {
    let mut window = Window::new();
    window.fake(PageId::Appearance).shortcuts = true;
    window.key(Keysym::Escape, None, Modifiers::default());
    assert_eq!(window.shell.focus, Focus::Page);
    let width = layout::sidebar(&window.shell).width;
    window.key(Keysym::F8, None, Modifiers::default());
    window.forget();
    window.key(Keysym::Left, None, Modifiers::default());
    assert_eq!(
        layout::sidebar(&window.shell).width,
        width - seeddesk_ui::appearance::metric(8)
    );
    assert!(window
        .told()
        .iter()
        .all(|(_, told)| matches!(told, Told::Size(..))));
    window.key(Keysym::Escape, None, Modifiers::default());
    assert_eq!(layout::sidebar(&window.shell).width, width);
    assert!(!window.shell.sidebar_split.has_keys());
    assert!(window
        .told()
        .iter()
        .all(|(_, told)| matches!(told, Told::Size(..))));

    window.key(Keysym::F8, None, Modifiers::default());
    window.key(Keysym::Left, None, Modifiers::default());
    window.key(Keysym::Return, None, Modifiers::default());
    assert_eq!(
        layout::sidebar(&window.shell).width,
        width - seeddesk_ui::appearance::metric(8)
    );
    window.key(Keysym::F8, None, Modifiers::default());
    window.key(Keysym::F8, None, Modifiers::default());
    assert!(window.fake(PageId::Appearance).divider.has_keys());
    window.key(Keysym::F8, None, Modifiers::default());
    window.key(Keysym::F8, None, Modifiers::default());
    window.forget();
    window.key(Keysym::r, Some("r"), Modifiers::default());
    assert!(!window.shell.sidebar_split.has_keys());
    assert_eq!(window.told(), [(PageId::Appearance, Told::Command(1))]);
}

#[test]
fn point_at_the_sidebar_divider_names_what_it_lies_between() {
    let mut window = Window::new();
    let split = layout::split(&window.shell);
    let (x, y) = (f64::from(split.divider.x), f64::from(split.grip.centre_y()));
    let answer = super::inspect::payload(&mut window.shell, x, y).expect("an answer");
    let nodes = answer["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert_eq!(
        nodes[1]["label"],
        "Divider between the sidebar and the Appearance page"
    );
    assert_eq!(nodes[1]["role"], split_pane::ROLE);
    assert_eq!(nodes[1]["interactive"], true);
    let json = serde_json::to_string(&nodes[1]).unwrap();
    assert!(
        json.contains(seeddesk_app_drawing::package_file!("src/shell/layout.rs")),
        "{json}"
    );

    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    let divider = inventory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["control_id"] == "settings-sidebar-divider")
        .expect("the divider is in the inventory")
        .clone();
    assert_eq!(divider["label"], nodes[1]["label"]);
    assert_eq!(divider["region"], nodes[1]["region"]);
    assert_eq!(divider["interaction"]["supports_press"], false);
    assert_eq!(divider["interaction"]["focused"], false);
    window.key(Keysym::F8, None, Modifiers::default());
    let inventory = super::inspect::inventory(&mut window.shell, 512).unwrap();
    assert!(inventory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| node["control_id"] == "settings-sidebar-divider"
            && node["interaction"]["focused"] == true));
}

#[test]
fn where_the_dividers_were_left_is_where_they_open() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("settings-dividers");
    let memory = Memory::at(scratch.join("panes.json"));
    memory.remember("sidebar", Some(300)).expect("written");
    memory.remember("fake", Some(77)).expect("written");
    let mut window = Window::new();
    window.forget();
    window.shell.remember_in(memory.clone());
    assert_eq!(layout::sidebar(&window.shell).width, 300);
    let area = layout::page(&window.shell);
    assert!(window
        .told()
        .contains(&(PageId::Appearance, Told::Size(area.width, area.height))));
    assert_eq!(window.fake(PageId::Appearance).divider.chosen(), Some(77));
    window.click_target(Target::Page(PageId::Language));
    assert_eq!(window.fake(PageId::Language).divider.chosen(), Some(77));

    window.key(Keysym::F8, None, Modifiers::default());
    window.key(Keysym::Left, None, Modifiers::default());
    window.key(Keysym::Return, None, Modifiers::default());
    assert_eq!(
        memory.recall("sidebar"),
        Some(300 - seeddesk_ui::appearance::metric(8))
    );
}

#[test]
fn search_keeps_typing_and_editing_keys_but_page_refresh_still_works() {
    let mut window = Window::new();
    window.fake(PageId::Appearance).shortcuts = true;
    window.type_text("hear1m");
    assert_eq!(window.shell.search.text(), "hear1m");
    assert!(!window
        .told()
        .iter()
        .any(|(_, told)| matches!(told, Told::Command(_))));
    window.key(Keysym::Left, None, Modifiers::default());
    window.key(Keysym::Delete, None, Modifiers::default());
    assert_eq!(window.shell.search.text(), "hear1");
    for key in [
        Keysym::Up,
        Keysym::Down,
        Keysym::Home,
        Keysym::End,
        Keysym::Page_Up,
        Keysym::Page_Down,
    ] {
        window.key(key, None, Modifiers::default());
    }
    assert!(!window
        .told()
        .iter()
        .any(|(_, told)| matches!(told, Told::Command(_))));
    window.key(Keysym::F5, None, Modifiers::default());
    window.key(Keysym::r, Some("\u{12}"), CTRL);
    assert_eq!(
        window
            .told()
            .iter()
            .filter(|(_, told)| *told == Told::Command(1))
            .count(),
        2
    );
    window.key(Keysym::Escape, None, Modifiers::default());
    assert_eq!(window.shell.search.text(), "");
    window.key(Keysym::Escape, None, Modifiers::default());
    assert_eq!(window.shell.focus, Focus::Page);
    window.forget();
    window.key(Keysym::m, Some("m"), Modifiers::default());
    assert!(window
        .told()
        .contains(&(PageId::Appearance, Told::Command(3))));
    window.key(Keysym::f, Some("\u{6}"), CTRL);
    assert_eq!(window.shell.focus, Focus::Search);
    window.type_text("h");
    assert_eq!(
        window.shell.search.text(),
        "h",
        "disabled commands must not swallow typing"
    );
}

#[test]
fn repeated_space_still_types_and_repeated_navigation_still_reaches_the_page() {
    let mut window = Window::new();
    assert!(window.key_repeat(Keysym::space, Some(" "), Modifiers::default(), true));
    assert_eq!(window.shell.search.text(), " ");
    window.fake(PageId::Appearance).shortcuts = true;
    window.shell.focus_on(Focus::Page, &mut window.input);
    window.log.borrow_mut().clear();
    assert!(window.key_repeat(Keysym::Up, None, Modifiers::default(), true));
    assert!(window
        .told()
        .contains(&(PageId::Appearance, Told::Command(4))));
}

#[test]
fn only_the_page_with_keyboard_authority_can_consume_keys_before_commands() {
    let mut window = Window::new();
    let id = window.shell.selected;
    window.fake(id).shortcuts = true;
    window.shell.focus_on(Focus::Page, &mut window.input);
    let event = KeyEvent {
        time: 0,
        raw_code: 0,
        keysym: Keysym::Return,
        utf8: None,
    };
    let mut key = seeddesk_app_window::shell::Key {
        event: &event,
        modifiers: Default::default(),
        seat: Default::default(),
        repeat: true,
        command: None,
    };
    assert!(window.shell.key_before_commands(&mut window.input, &key));
    key.repeat = false;
    assert!(!window.shell.key_before_commands(&mut window.input, &key));
    key.repeat = true;
    window.shell.focus_on(Focus::Search, &mut window.input);
    assert!(!window.shell.key_before_commands(&mut window.input, &key));
    window.shell.focus_on(Focus::Page, &mut window.input);
    window.shell.keyboard_entered(&mut window.input, false);
    assert!(!window.shell.key_before_commands(&mut window.input, &key));
    window.shell.keyboard_entered(&mut window.input, true);
    assert!(window.shell.key_before_commands(&mut window.input, &key));
    let mut open = window.opener();
    window
        .shell
        .select(PageId::Bluetooth, &mut window.input, &mut open);
    assert!(
        !window.shell.key_before_commands(&mut window.input, &key),
        "retained hidden pages have no input authority"
    );
}

#[test]
fn the_window_finds_a_tab_by_its_type() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let visibility = Rc::new(RefCell::new(Vec::new()));
    let mut shell = super::Shell::new(Text::new().unwrap());
    shell.resized(1200, 760);
    let mut input = Input::new(Clipboard::default());
    let mut open = |id| -> Box<dyn Page> {
        assert_eq!(id, PageId::Network);
        Box::new(crate::tabbed::Tabbed::new(
            Text::new().unwrap(),
            crate::page::entry(id).tabbed(),
            vec![
                Fake::opened(PageId::Mouse, &log, &visibility),
                Fake::opened(PageId::Sound, &log, &visibility),
            ],
        ))
    };
    shell.select(PageId::Network, &mut input, &mut open);
    assert_eq!(
        shell.page_mut::<Fake>(PageId::Network).map(|fake| fake.id),
        Some(PageId::Mouse)
    );
}

/// A page of one line of text, which ignores the pointer so the window's text selection gets it.
struct Lettered {
    text: Text,
    words: &'static str,
    unsaved: bool,
}

impl Lettered {
    /// Clear of the sidebar divider's grip, and where the sidebar's rows have their icons and no
    /// text at the same place in the window.
    const LEFT: i32 = 24;
    const BASELINE: i32 = 300;

    fn page(words: &'static str, unsaved: bool) -> Box<dyn Page> {
        Box::new(Self {
            text: Text::new().unwrap(),
            words,
            unsaved,
        })
    }
}

impl Page for Lettered {
    fn preclose(&self) -> crate::page::Preclose<'_> {
        if self.unsaved {
            crate::page::Preclose::Unsaved("the sound settings")
        } else {
            crate::page::Preclose::Clean
        }
    }
    fn resized(&mut self, _: i32, _: i32) {}
    fn set_scale(&mut self, _: i32) {}
    fn poll(&mut self, _: Option<&mut Input>, _: Instant) -> bool {
        false
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        self.text.draw(
            canvas,
            Self::LEFT,
            Self::BASELINE,
            self.words,
            16.0,
            crate::theme::text(),
        );
    }
    fn key(&mut self, _: &mut Input, _: &KeyEvent, _: Modifiers) -> bool {
        false
    }
    fn keyboard_focus(&mut self, _: &mut Input, _: bool) -> bool {
        false
    }
    fn pointer(
        &mut self,
        _: &mut Input,
        _: &PointerEventKind,
        _: (f64, f64),
        _: Modifiers,
    ) -> bool {
        false
    }
    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        None
    }
    fn inspect(&mut self, _: f64, _: f64) -> Option<serde_json::Value> {
        None
    }
    fn inventory(&mut self, _: u32) -> Option<serde_json::Value> {
        None
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

type TestWindow = seeddesk_app_window::shell::test::TestWindow<crate::Settings>;

const WORDS: &str = "Words of a page";

fn lettered_window(page: Box<dyn Page>, scale: i32) -> TestWindow {
    let mut window = crate::test_support::open_page_window(900, 700, PageId::Sound, page, true);
    window.set_scale(scale);
    // The press that brings the keyboard into the page is the window's own.
    window.with(|settings, desk| settings.shell.focus_on(Focus::Page, desk.fields()));
    window.repaint();
    window
}

/// Where the window says `words` stand, in logical pixels.
#[track_caller]
fn shown_at(window: &TestWindow, words: &str, scale: i32) -> seeddesk_app_drawing::geom::Rect {
    let found: Vec<_> = window
        .shown_lines()
        .into_iter()
        .filter(|(text, _)| text == words)
        .collect();
    let [(_, area)] = found[..] else {
        panic!("{words:?} is recorded once: {found:?}");
    };
    seeddesk_app_drawing::geom::Rect::new(
        area.x / scale,
        area.y / scale,
        area.width / scale,
        area.height / scale,
    )
}

#[track_caller]
fn the_page_text_is_selected_where_it_is_seen(page: Box<dyn Page>, scale: i32, below: i32) {
    let mut window = lettered_window(page, scale);
    let page_area = layout::page(&window.app_mut().shell);
    let line = shown_at(&window, WORDS, scale);
    let baseline = page_area.y + below + Lettered::BASELINE;
    assert!(
        (line.x - page_area.x - Lettered::LEFT).abs() <= 1,
        "{line:?} in {page_area:?}"
    );
    assert!(
        line.y < baseline && baseline <= line.bottom() && line.height < 40,
        "{line:?} stands on {baseline}"
    );

    let highlight = seeddesk_app_drawing::theme::field_selection();
    assert_eq!(window.frame().count(line, highlight), 0);
    let y = f64::from(baseline - 4);
    let (from, to) = (f64::from(line.x) + 0.5, f64::from(line.right()) + 4.0);
    assert!(window.selects_text_at(from, y, false));
    window.drag((from, y), (to, y), 4);
    assert!(
        window.frame().count(line, highlight) > 100,
        "the highlight is laid behind the words where they are seen"
    );
    window.chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some(WORDS));
}

#[test]
fn a_pages_text_is_selected_and_copied_where_the_window_shows_it() {
    for scale in [1, 2] {
        the_page_text_is_selected_where_it_is_seen(Lettered::page(WORDS, false), scale, 0);
    }
}

fn lettered_tabs() -> Box<dyn Page> {
    Box::new(crate::tabbed::Tabbed::new(
        Text::new().unwrap(),
        crate::page::entry(PageId::Network).tabbed(),
        vec![
            Lettered::page(WORDS, false),
            Lettered::page("Words of a tab not shown", false),
        ],
    ))
}

#[test]
fn a_tabs_text_is_selected_and_copied_where_the_window_shows_it() {
    for scale in [1, 2] {
        let strip = seeddesk_ui::appearance::metric(40);
        the_page_text_is_selected_where_it_is_seen(lettered_tabs(), scale, strip);
    }
}

#[test]
fn a_drag_over_the_sidebar_selects_no_page_text() {
    for page in [Lettered::page(WORDS, false), lettered_tabs()] {
        let mut window = lettered_window(page, 1);
        let x = f64::from(Lettered::LEFT + 2);
        // Where the page's text would stand if the page began at the window's corner.
        for y in [Lettered::BASELINE - 4, Lettered::BASELINE + 36] {
            let y = f64::from(y);
            assert!(!window
                .stack_at(x, y)
                .iter()
                .any(|line| line.contains(WORDS)));
            assert!(!window.selects_text_at(x, y, true));
            window.hold(seeddesk_app_window::shell::test::ALT);
            // Released on another row, which opens no page.
            window.drag((x, y), (x, y + 200.0), 4);
            window.hold(Modifiers::default());
            window.chord(CTRL, Keysym::c);
            assert_eq!(window.copied_text(), None);
        }
    }
}

#[test]
fn a_question_over_the_window_covers_the_pages_text() {
    let mut window = lettered_window(Lettered::page(WORDS, true), 1);
    let line = shown_at(&window, WORDS, 1);
    let (x, y) = (f64::from(line.x) + 1.0, f64::from(line.centre_y()));
    assert!(window.selects_text_at(x, y, false));
    window.ask_to_close();
    window.repaint();
    assert!(window.app_mut().shell.leaving.asking());
    assert!(!window.selects_text_at(x, y, true));
}

#[test]
fn alt_left_and_alt_right_walk_the_pages_shown_before() {
    const ALT: Modifiers = Modifiers {
        ctrl: false,
        alt: true,
        shift: false,
        caps_lock: false,
        logo: false,
        num_lock: false,
    };
    let mut window = Window::new();
    let offered = |window: &Window| {
        let table = window.shell.command_table();
        [5, 6].map(|way| table.get(way).expect("a way through the pages").enabled)
    };
    assert_eq!(offered(&window), [false, false]);
    assert!(
        !window.key(Keysym::Left, None, ALT),
        "nowhere to go back to"
    );
    window.click_target(Target::Page(PageId::Keyboard));
    window.show("sound", None);
    assert_eq!(offered(&window), [true, false]);

    // From the page as from the search, whose own field leaves these keys alone.
    assert!(window.key(Keysym::Left, None, ALT));
    assert_eq!(window.shell.selected, PageId::Keyboard);
    assert_eq!(offered(&window), [true, true]);
    window.shell.focus_on(Focus::Search, &mut window.input);
    assert!(window.key(Keysym::Left, None, ALT));
    assert_eq!(window.shell.selected, PageId::Appearance);
    assert_eq!(window.shell.focus, Focus::Search, "the keyboard stays put");
    assert_eq!(offered(&window), [false, true]);
    assert!(window.key(Keysym::Right, None, ALT));
    assert_eq!(window.shell.selected, PageId::Keyboard);

    // Going elsewhere from here leaves nothing to go forward to.
    window.show("fun", None);
    assert_eq!(offered(&window), [true, false]);
    assert!(!window.key(Keysym::Right, None, ALT));
    assert!(window.key(Keysym::Left, None, ALT));
    assert_eq!(window.shell.selected, PageId::Keyboard);
}

#[test]
fn the_command_sheet_says_what_each_page_is_and_keeps_its_neighbours_together() {
    use seeddesk_app_drawing::icon::Common;
    let window = Window::new();
    let table = window.shell.command_table();
    let search = table.get(1).expect("the search");
    assert_eq!(search.icon, Common::Search.into());
    let at = |action: u32| {
        table
            .commands
            .iter()
            .position(|command| command.action == action)
            .expect("the command is in the sheet")
    };
    assert_eq!(at(3), at(2) + 1, "Next page stands after Previous page");
    for page in PageId::ALL {
        let entry = crate::page::entry(page);
        let command = table.get(100 + page as u32).expect("every page is there");
        assert_eq!(command.group, entry.group.label());
        assert_eq!(command.detail, entry.display_summary());
    }
    assert!(
        table
            .filtered("pairing")
            .iter()
            .chain(&table.filtered("remember them"))
            .any(|command| command.action == 100 + PageId::Bluetooth as u32),
        "a page is found by what it is for"
    );
}

#[test]
fn a_press_the_page_ignores_takes_the_keyboard_and_is_drawn_on_the_next_turn() {
    struct Ignoring;
    impl Page for Ignoring {
        crate::test_support::stub_page_methods! {}
    }
    let mut window = Window::new();
    window
        .shell
        .install_page(PageId::Appearance, Box::new(Ignoring));
    let (x, y) = rect_centre(layout::page(&window.shell));
    window.pointer(pointer_motion(0), x, y);
    assert_eq!(window.shell.focus, Focus::Search);
    assert!(
        !window.pointer(left_press(0), x, y),
        "the press is still free to select the text under it"
    );
    assert_eq!(window.shell.focus, Focus::Page);
    let now = Instant::now();
    assert!(
        window.shell.poll(&mut window.input, now),
        "the search is drawn without the keyboard"
    );
    assert!(!window.shell.poll(&mut window.input, now), "once");
}
