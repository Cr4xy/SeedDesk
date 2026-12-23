use super::DropdownOption;
use crate::form::{Action, App, Key, Row, RowKind, View};
use crate::shared::canvas::Canvas;
use crate::shared::field_input::Host;
use crate::shared::geom::Rect;
use seeddesk_ui::{TextFieldKey, TextFieldModifiers};
use std::sync::mpsc::Receiver;

const PLAIN: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: false,
    alt: false,
    logo: false,
};

fn programs(count: usize) -> Vec<DropdownOption> {
    (0..count)
        .map(|index| DropdownOption::new(format!("program:{index}"), format!("Program {index}")))
        .collect()
}

fn rows(count: usize, chosen: Option<usize>) -> Vec<Row> {
    vec![
        Row::text("about", "Which program opens web links."),
        Row::dropdown("browser", "Web browser", programs(count), chosen, true),
        Row::button("refresh", "Read again", true),
    ]
}

fn form(count: usize, chosen: Option<usize>) -> (App, Receiver<(u64, Action)>) {
    let (mut app, actions) = App::detached(rows(count, chosen));
    app.resized(640, 560);
    (app, actions)
}

fn shown(app: &App, id: &str) -> (usize, Rect) {
    app.layout()
        .into_iter()
        .find(|(index, _)| app.view.rows[*index].id == id)
        .expect("the row is shown")
}

fn field(app: &App) -> Rect {
    let (index, rect) = shown(app, "browser");
    app.dropdown_field(index, rect).expect("a dropdown's field")
}

fn centre(area: Rect) -> (f64, f64) {
    (f64::from(area.centre_x()), f64::from(area.centre_y()))
}

fn click(app: &mut App, (x, y): (f64, f64)) {
    app.pointer_moved(x, y);
    app.press(x, y);
    app.release(x, y);
}

fn sent(actions: &Receiver<(u64, Action)>) -> Vec<String> {
    actions
        .try_iter()
        .filter_map(|(_, action)| match action {
            Action::Activate { id, .. } => Some(id),
            Action::Edit { .. } => None,
        })
        .collect()
}

#[test]
fn a_press_opens_the_list_at_the_chosen_answer_and_choosing_another_tells_the_model() {
    let (mut app, actions) = form(4, Some(2));
    let boxed = app.field_box(&app.view.rows[1], shown(&app, "browser").1);
    assert_eq!(
        boxed,
        field(&app),
        "the field stands where a field row's box does"
    );
    let target = centre(field(&app));
    click(&mut app, target);
    assert!(app.dropdown_open_on("browser"));
    assert_eq!(app.focus.as_deref(), Some("browser"));
    let (_, open, list) = app.open_dropdown().expect("the list stands open");
    assert_eq!(open.highlighted(), 2, "opening highlights what is chosen");
    assert!(
        list.frame.y >= field(&app).bottom(),
        "it opens below its field"
    );
    assert!(sent(&actions).is_empty(), "opening chooses nothing");

    let other = super::combobox::option(&list, 0).expect("the first answer has a row");
    click(&mut app, centre(other));
    assert!(app.open_dropdown().is_none(), "choosing closes the list");
    assert_eq!(sent(&actions), ["program:0"]);
    assert!(
        !app.enabled(&app.view.rows[1]),
        "the row waits for the model's answer as a pressed button does"
    );
}

#[test]
fn choosing_the_answer_already_chosen_tells_the_model_nothing() {
    let (mut app, actions) = form(3, Some(1));
    assert!(app.open_dropdown_at("browser"));
    assert!(app.key(Key::Enter, PLAIN, None));
    assert!(app.open_dropdown().is_none());
    assert!(sent(&actions).is_empty());
}

#[test]
fn a_row_that_repeats_its_chosen_answer_tells_the_model_when_it_is_chosen_again() {
    let mut all = rows(3, Some(1));
    all[1] = all[1].clone().repeating_chosen(true);
    let (mut app, actions) = App::detached(all);
    app.resized(640, 560);
    assert!(app.open_dropdown_at("browser"));
    assert!(app.key(Key::Enter, PLAIN, None));
    assert!(app.open_dropdown().is_none());
    assert_eq!(sent(&actions), ["program:1"]);
}

#[test]
fn the_keys_open_move_and_choose_and_escape_closes_having_chosen_nothing() {
    let (mut app, actions) = form(5, None);
    app.focus = Some("browser".to_owned());
    assert!(app.key(Key::Character, PLAIN, Some(" ")), "Space opens it");
    assert!(app.dropdown_open_on("browser"));
    assert!(
        app.text_field().is_none(),
        "no key reaches a field under it"
    );
    app.key(Key::Down, PLAIN, None);
    app.key(Key::Down, PLAIN, None);
    assert!(
        app.key(Key::Escape, PLAIN, None),
        "the window does not close"
    );
    assert!(app.open_dropdown().is_none());
    assert!(sent(&actions).is_empty());
    assert!(
        !app.key(Key::Escape, PLAIN, None),
        "a second Escape is the window's"
    );

    let alt = TextFieldModifiers { alt: true, ..PLAIN };
    assert!(app.key(Key::Down, alt, None), "Alt+Down opens it");
    app.key(Key::End, PLAIN, None);
    app.key(Key::Up, PLAIN, None);
    assert!(app.key(Key::Enter, PLAIN, None));
    assert_eq!(sent(&actions), ["program:3"]);

    let (mut app, _) = form(5, None);
    app.focus = Some("browser".to_owned());
    assert!(app.key(Key::Enter, PLAIN, None), "Enter opens it too");
    assert!(app.dropdown_open_on("browser"));
    assert!(app.key(Key::Tab(false), PLAIN, None));
    assert!(app.open_dropdown().is_none(), "Tab puts it away");
    assert_eq!(app.focus.as_deref(), Some("browser"));
}

#[test]
fn a_press_off_the_list_puts_it_away_and_does_nothing_more() {
    // The button stands above the dropdown, where its list does not reach.
    let (mut app, actions) = App::detached(vec![
        Row::button("refresh", "Read again", true),
        Row::dropdown("browser", "Web browser", programs(3), Some(0), true),
    ]);
    app.resized(640, 560);
    assert!(app.open_dropdown_at("browser"));
    let list = Rect::from(app.open_dropdown().unwrap().2.frame);
    let (_, button) = shown(&app, "refresh");
    assert!(!list.holds(centre(button).0, centre(button).1));
    click(&mut app, centre(button));
    assert!(app.open_dropdown().is_none());
    assert!(
        sent(&actions).is_empty(),
        "the button under it was not pressed"
    );
}

#[test]
fn the_wheel_over_a_long_list_scrolls_it_and_the_form_stays_put() {
    let (mut app, _) = form(40, Some(0));
    assert!(app.open_dropdown_at("browser"));
    let list = app.open_dropdown().unwrap().2;
    assert!(list.scrolls());
    app.pointer_moved(
        f64::from(list.frame.x + 8),
        f64::from(list.frame.y + list.frame.height / 2),
    );
    assert!(app.scroll_by(3));
    assert_eq!(app.open_dropdown().unwrap().2.first, 3);
    app.pointer_moved(1.0, 1.0);
    assert!(!app.scroll_by(3), "off the list the wheel does nothing");
    assert_eq!(
        app.scroll.offset(),
        0,
        "and the form did not scroll under it"
    );
}

#[test]
fn a_list_whose_answers_change_under_it_closes() {
    let (mut app, _) = form(3, Some(0));
    assert!(app.open_dropdown_at("browser"));
    let mut same = app.view.clone();
    same.notice = Some("Something to say".into());
    assert!(app.rebuild_presentation(same, None));
    assert!(
        app.dropdown_open_on("browser"),
        "an unrelated change keeps it"
    );
    let changed = View {
        rows: rows(4, Some(0)),
        ..app.view.clone()
    };
    assert!(app.rebuild_presentation(changed, None));
    assert!(app.open_dropdown().is_none());
}

#[test]
fn a_dropdown_offering_very_many_answers_is_still_shown() {
    let (mut app, _) = form(3, None);
    let long = View {
        rows: rows(super::MAX_OPTIONS + 1, None),
        ..app.view.clone()
    };
    assert!(app.rebuild_presentation(long, None));
    assert!(app.open_dropdown_at("browser"));
    assert!(app.key(Key::End, PLAIN, None));
    let (_, open, _) = app.open_dropdown().expect("the list stands open");
    assert_eq!(open.highlighted(), super::MAX_OPTIONS);
}

#[test]
fn a_disabled_dropdown_does_not_open() {
    let (mut app, actions) = App::detached(vec![Row::dropdown(
        "browser",
        "Web browser",
        programs(3),
        Some(0),
        false,
    )]);
    app.resized(640, 560);
    let target = centre(field(&app));
    click(&mut app, target);
    assert!(app.open_dropdown().is_none());
    assert!(!app.open_dropdown_at("browser"));
    assert!(sent(&actions).is_empty());
}

#[test]
fn its_command_opens_it() {
    let (mut app, _) = form(3, Some(0));
    let table = app.command_table();
    let entry = table
        .commands
        .iter()
        .find(|entry| entry.name == "Choose Web browser")
        .expect("the row's command");
    assert!(entry.enabled);
    let action = entry.action;
    assert!(app.run_table_command(action));
    assert!(app.dropdown_open_on("browser"));
    assert!(
        app.command_table()
            .commands
            .iter()
            .all(|entry| !entry.enabled),
        "the open list has the keys"
    );
}

#[test]
fn the_field_says_the_chosen_answer_or_the_placeholder_and_the_list_is_drawn_over_the_rows() {
    let (mut app, _) = App::detached(vec![
        Row::dropdown("browser", "Web browser", programs(3), None, true)
            .with_placeholder("None chosen"),
        Row::button("refresh", "Read again", true),
    ]);
    app.resized(640, 560);
    let RowKind::Dropdown(row) = &app.view.rows[0].kind else {
        panic!("a dropdown row");
    };
    assert_eq!(row.shown(), ("None chosen", false));
    let painted = |app: &App| {
        let mut bytes = vec![0_u8; usize::try_from(app.width * app.height * 4).unwrap()];
        crate::paint::frame(&mut Canvas::new(&mut bytes, app.width, app.height, 1), app);
        bytes
    };
    let closed = painted(&app);
    assert!(app.open_dropdown_at("browser"));
    let list = Rect::from(app.open_dropdown().unwrap().2.frame);
    let open = painted(&app);
    let differs = |area: Rect| {
        (area.y..area.bottom()).any(|y| {
            (area.x..area.right()).any(|x| {
                let at = usize::try_from((y * app.width + x) * 4).unwrap();
                closed[at..at + 4] != open[at..at + 4]
            })
        })
    };
    assert!(differs(list), "the open list is drawn");

    let chosen = Row::dropdown("browser", "Web browser", programs(3), Some(2), true);
    let RowKind::Dropdown(row) = &chosen.kind else {
        panic!("a dropdown row");
    };
    assert_eq!(row.shown(), ("Program 2", true));
    assert_eq!(
        Row::dropdown("browser", "Web browser", programs(2), Some(5), true).kind,
        RowKind::Dropdown(Box::new(super::DropdownRow {
            options: programs(2),
            chosen: None,
            placeholder: String::new(),
            repeats: false,
        })),
        "an answer past the end is no answer"
    );
}

#[test]
fn point_at_names_the_list_and_its_answers_and_the_inventory_says_what_is_chosen() {
    let (mut app, _) = form(3, Some(1));
    let (x, y) = centre(field(&app));
    let closed = crate::inspect::payload(&app, x, y).expect("the row answers");
    assert_eq!(closed.nodes.last().unwrap().role, "combobox");

    let inventory = crate::inspect::inventory(&app, 64);
    let node = inventory
        .nodes
        .iter()
        .find(|node| node.role == "combobox")
        .expect("the dropdown in the inventory");
    assert_eq!(node.control_id.as_deref(), Some("browser"));
    assert_eq!(node.interaction.expanded, Some(false));
    assert_eq!(
        node.value,
        Some(seeddesk_app_ui::inventory::Value::text("Program 1", None))
    );

    assert!(app.open_dropdown_at("browser"));
    let list = app.open_dropdown().unwrap().2;
    let option = super::combobox::option(&list, 2).unwrap();
    let (x, y) = centre(option);
    let pointed = crate::inspect::payload(&app, x, y).expect("the list answers");
    let item = pointed.nodes.last().unwrap();
    assert_eq!(item.role, "menuitem");
    assert_eq!(item.label, "Program 2");

    let inventory = crate::inspect::inventory(&app, 64);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.role == "combobox" && node.interaction.expanded == Some(true)));
    let items: Vec<_> = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "menuitem")
        .collect();
    assert_eq!(items.len(), 3);
    assert_eq!(
        items
            .iter()
            .filter(|node| node.interaction.selected == Some(true))
            .count(),
        1,
        "the chosen answer is the selected one"
    );

    let geometry = crate::inspect::focus_geometry(&app).unwrap();
    assert_eq!(geometry.target, "dropdown-browser-1");
    assert!(geometry.rectangle.is_some());
}

#[test]
fn home_and_end_reach_the_first_and_last_answer_of_an_open_list() {
    let (mut app, actions) = form(40, Some(20));
    assert!(app.open_dropdown_at("browser"));
    let highlighted = |app: &App| app.open_dropdown().unwrap().1.highlighted();
    assert!(app.key(Key::Field(TextFieldKey::End), PLAIN, None));
    assert_eq!(highlighted(&app), 39);
    assert!(app.key(Key::Field(TextFieldKey::Home), PLAIN, None));
    assert_eq!(highlighted(&app), 0);
    assert!(app.key(Key::Enter, PLAIN, None));
    assert_eq!(sent(&actions), ["program:0"]);
}
