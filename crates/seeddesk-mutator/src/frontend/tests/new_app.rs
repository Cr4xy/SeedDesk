use super::*;
use crate::frontend::headless::HeadlessMutator;

fn open_form() -> HeadlessMutator {
    let mut window = HeadlessMutator::open_with_providers();
    window.focus();
    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Title
    );
    window
}

fn editor(window: &HeadlessMutator, field: NewAppField) -> &Editor {
    window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .editor(field)
        .unwrap()
}

fn paste_reply(window: &mut HeadlessMutator, target: &str, content: io::Result<PastedContent>) {
    let destination = window.mutator.paste_destination(target);
    deliver_paste_event(window, destination, target, content);
}

fn point(window: &HeadlessMutator, field: NewAppField, prefix: &str, row: i32) -> (f64, f64) {
    let area = window
        .mutator
        .picker_layout()
        .form
        .unwrap()
        .field(field)
        .unwrap();
    (
        f64::from(area.x + NEW_APP_TEXT_INSET)
            + f64::from(text_width(
                &window.mutator.font,
                prefix,
                new_app_field_text_size(),
            )),
        f64::from(area.y + NEW_APP_FIELD_PADDING + row * new_app_line_height()) + 4.0,
    )
}

#[test]
fn new_app_fields_sweep_copy_cut_paste_and_restore_the_selection() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    for field in [NewAppField::Title, NewAppField::Description] {
        let area = window
            .mutator
            .picker_layout()
            .form
            .unwrap()
            .field(field)
            .unwrap();
        window.click_area(area);
        window.press_key(Keysym::a, Some("A café timer"));
        window.sweep(
            point(&window, field, "A ", 0),
            point(&window, field, "A café", 0),
        );
        assert_eq!(editor(&window, field).selected_text(), Some("café"));
        assert!(
            window.mutator.pointer_drag.is_none(),
            "release ends the sweep"
        );
        window.draw();

        window.ctrl_key(Keysym::c);
        assert_eq!(window.copied_text().as_deref(), Some("café"));
        window.ctrl_key(Keysym::x);
        assert_eq!(editor(&window, field).text(), "A  timer");
        window.ctrl_key(Keysym::z);
        assert_eq!(editor(&window, field).selected_text(), Some("café"));
        window.ctrl_shift_key(Keysym::z, true);
        assert_eq!(editor(&window, field).text(), "A  timer");
        window.ctrl_key(Keysym::v);
        assert_eq!(editor(&window, field).text(), "A café timer");
        window.ctrl_key(Keysym::a);
        window.press_key(Keysym::r, Some("Replacement"));
        assert_eq!(editor(&window, field).text(), "Replacement");
        window.ctrl_key(Keysym::z);
        assert_eq!(editor(&window, field).selected_text(), Some("A café timer"));
    }
}

#[test]
fn new_app_word_sweeps_extend_by_whole_words_in_both_directions() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    for field in [NewAppField::Title, NewAppField::Description] {
        window.click_area(
            window
                .mutator
                .picker_layout()
                .form
                .unwrap()
                .field(field)
                .unwrap(),
        );
        window.press_key(Keysym::a, Some("one café three four"));
        let middle = point(&window, field, "one ca", 0);
        window.double_sweep(middle, middle);
        assert_eq!(editor(&window, field).selected_text(), Some("café"));
        window.double_sweep(middle, point(&window, field, "one café th", 0));
        assert_eq!(editor(&window, field).selected_text(), Some("café three"));
        window.double_sweep(middle, point(&window, field, "o", 0));
        assert_eq!(editor(&window, field).selected_text(), Some("one café"));
    }
}

#[test]
fn new_app_typing_history_is_independent_and_word_deletion_is_undoable() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    for c in "Focus timer".chars() {
        window.press_key(Keysym::a, Some(&c.to_string()));
    }
    window.ctrl_key(Keysym::z);
    assert_eq!(editor(&window, NewAppField::Title).text(), "Focus ");
    window.ctrl_key(Keysym::y);
    assert_eq!(editor(&window, NewAppField::Title).text(), "Focus timer");
    window.ctrl_key(Keysym::BackSpace);
    assert_eq!(editor(&window, NewAppField::Title).text(), "Focus ");
    window.ctrl_key(Keysym::z);
    window.press_key(Keysym::Tab, None);
    window.press_key(Keysym::a, Some("Count down"));
    window.ctrl_key(Keysym::z);
    assert!(editor(&window, NewAppField::Description).text().is_empty());
    assert_eq!(editor(&window, NewAppField::Title).text(), "Focus timer");
    window.ctrl_key(Keysym::y);
    window.ctrl_shift_key(Keysym::Left, true);
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some("down")
    );
    window.press_key(Keysym::Delete, None);
    assert_eq!(editor(&window, NewAppField::Description).text(), "Count ");
    window.ctrl_key(Keysym::z);
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some("down")
    );
}

#[test]
fn new_app_description_navigation_keeps_columns_and_selects_lines_and_pages() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    window.press_key(Keysym::Tab, None);
    window.press_key(Keysym::a, Some("abcdef\nx\nabcdef\nlast\nlast\nlast"));
    window.ctrl_key(Keysym::Home);
    for _ in 0..5 {
        window.press_key(Keysym::Right, None);
    }
    window.press_key(Keysym::Down, None);
    assert_eq!(editor(&window, NewAppField::Description).caret(), 8);
    window.press_key(Keysym::Down, None);
    assert_eq!(editor(&window, NewAppField::Description).caret(), 14);
    window.press_key(Keysym::Home, None);
    assert_eq!(editor(&window, NewAppField::Description).caret(), 9);
    shift_key(&mut window, Keysym::End);
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some("abcdef")
    );
    window.ctrl_key(Keysym::Home);
    let rows = new_app_description_rows(
        window
            .mutator
            .picker_layout()
            .form
            .unwrap()
            .description
            .height,
    );
    shift_key(&mut window, Keysym::Page_Down);
    let text = editor(&window, NewAppField::Description)
        .selected_text()
        .unwrap();
    assert_eq!(text.lines().count(), rows.saturating_sub(1).max(1));
    window.ctrl_shift_key(Keysym::End, true);
    assert_eq!(
        editor(&window, NewAppField::Description).caret(),
        editor(&window, NewAppField::Description).text().len()
    );
    assert!(window.mutator.new_app.as_ref().unwrap().description_scroll > 0);
    window.ctrl_key(Keysym::Home);
    window.press_key(Keysym::Page_Down, None);
    window.press_key(Keysym::Page_Up, None);
    assert_eq!(editor(&window, NewAppField::Description).caret(), 0);
    shift_key(&mut window, Keysym::Return);
    assert!(editor(&window, NewAppField::Description)
        .text()
        .starts_with('\n'));
    assert!(
        window.mutator.new_app.is_some(),
        "Shift+Enter edits the description"
    );
}

#[test]
fn new_app_sweeps_follow_scrolled_text_and_stay_in_the_pressed_field() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    window.press_key(Keysym::Tab, None);
    window.press_key(
        Keysym::a,
        Some("zero\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight"),
    );
    window.ctrl_key(Keysym::Home);
    window.mutator.scroll_new_app_description(2);
    window.sweep(
        point(&window, NewAppField::Description, "", 0),
        point(&window, NewAppField::Description, "thr", 1),
    );
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some("two\nthr")
    );
    window.hold_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    window.click(point(&window, NewAppField::Description, "three", 1));
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some("two\nthree")
    );
    window.hold_modifiers(Modifiers::default());
    let start = point(&window, NewAppField::Description, "", 0);
    let outside = point(&window, NewAppField::Description, "", 7);
    window.sweep(start, outside);
    assert!(window.mutator.new_app.as_ref().unwrap().description_scroll > 2);
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Description
    );
    assert!(editor(&window, NewAppField::Title).text().is_empty());
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.new_app.is_none());
    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    window.ctrl_key(Keysym::z);
    assert!(
        editor(&window, NewAppField::Title).text().is_empty(),
        "a new form has fresh history"
    );
}

#[test]
fn new_app_paste_replies_keep_their_field_and_cannot_enter_a_reopened_form() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    let target = window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .paste_target(NewAppField::Title);
    window.press_key(Keysym::Tab, None);
    paste_reply(
        &mut window,
        &target,
        Ok(PastedContent::Text("A\nname".to_owned())),
    );
    assert_eq!(editor(&window, NewAppField::Title).text(), "A name");
    assert!(editor(&window, NewAppField::Description).text().is_empty());
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Description
    );
    let description = window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .paste_target(NewAppField::Description);
    paste_reply(
        &mut window,
        &description,
        Ok(PastedContent::Text("First\nSecond".to_owned())),
    );
    assert_eq!(
        editor(&window, NewAppField::Description).text(),
        "First\nSecond"
    );
    window.ctrl_key(Keysym::z);
    assert!(
        editor(&window, NewAppField::Description).text().is_empty(),
        "paste is one undo step"
    );
    window.press_key(Keysym::Escape, None);
    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    paste_reply(
        &mut window,
        &target,
        Ok(PastedContent::Text("late".to_owned())),
    );
    paste_reply(&mut window, &target, Err(io::Error::other("late failure")));
    assert!(editor(&window, NewAppField::Title).text().is_empty());
    assert!(window.mutator.new_app.as_ref().unwrap().error.is_none());
}

#[test]
fn new_app_refused_title_insertions_preserve_text_selection_and_history() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    let field = NewAppField::Title;
    window.click_area(
        window
            .mutator
            .picker_layout()
            .form
            .unwrap()
            .field(field)
            .unwrap(),
    );
    window.press_key(Keysym::a, Some("original"));
    window.ctrl_key(Keysym::a);
    window.press_key(Keysym::a, Some("replacement"));
    window.ctrl_key(Keysym::z);
    let before = editor(&window, field).clone();
    window.press_key(
        Keysym::a,
        Some(&"x".repeat(NewAppForm::field_limit(field) + 1)),
    );
    assert_eq!(editor(&window, field), &before);
    let refusal = window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .to_owned();
    assert!(
        refusal.contains("too long") && !refusal.chars().any(|c| c.is_ascii_digit()),
        "{refusal}"
    );
    window.press_key(Keysym::Left, None);
    assert!(
        window.mutator.new_app.as_ref().unwrap().error.is_some(),
        "navigation does not dismiss an edit refusal"
    );
    window.ctrl_key(Keysym::y);
    assert_eq!(editor(&window, field).text(), "replacement");
    assert!(window.mutator.new_app.as_ref().unwrap().error.is_none());
}

#[test]
fn new_app_wrapped_line_starts_keep_the_caret_on_the_targeted_row() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    window.press_key(Keysym::Tab, None);
    let text = "word ".repeat(80);
    window.press_key(Keysym::a, Some(&text));
    window.ctrl_key(Keysym::Home);
    let area = window.mutator.picker_layout().form.unwrap().description;
    let lines = new_app_description_lines(
        &window.mutator.font,
        &text,
        new_app_field_text_width(area, NewAppField::Description),
    );
    assert!(lines.len() > 3);
    window.click(point(&window, NewAppField::Description, "wo", 1));
    window.press_key(Keysym::Home, None);
    assert_eq!(
        editor(&window, NewAppField::Description).caret(),
        lines[1].start
    );
    assert_eq!(
        window
            .mutator
            .new_app
            .as_ref()
            .unwrap()
            .description_caret_line(&lines),
        1
    );
    window.press_key(Keysym::Down, None);
    assert_eq!(
        editor(&window, NewAppField::Description).caret(),
        lines[2].start
    );
    window.press_key(Keysym::Up, None);
    assert_eq!(
        editor(&window, NewAppField::Description).caret(),
        lines[1].start
    );
    shift_key(&mut window, Keysym::End);
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some(&text[lines[1].clone()])
    );
    window.sweep(
        point(&window, NewAppField::Description, "", 0),
        point(&window, NewAppField::Description, "", 1),
    );
    assert_eq!(
        editor(&window, NewAppField::Description).selected_text(),
        Some(&text[lines[0].clone()])
    );
    assert_eq!(
        window
            .mutator
            .new_app
            .as_ref()
            .unwrap()
            .description_caret_line(&lines),
        1
    );
    window.draw();
}

#[test]
fn new_app_title_sweeps_reach_text_beyond_the_horizontal_viewport() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    let text = "abcdefghij".repeat(12);
    window.press_key(Keysym::a, Some(&text));
    let area = window.mutator.picker_layout().form.unwrap().title;
    let title = editor(&window, NewAppField::Title);
    let line = window
        .mutator
        .font
        .editor_layout(title, new_app_field_text_size());
    let pan = crate::ui::paint::text_layout::editor_pan(
        &window.mutator.font,
        title,
        new_app_field_text_size(),
        new_app_field_text_width(area, NewAppField::Title) as f32,
    );
    let shown_start = line.hit_test(pan).byte;
    assert!(shown_start > 0);
    let end = (
        f64::from(area.x + NEW_APP_TEXT_INSET)
            + f64::from(line.caret_x(title.caret_position()).unwrap() - pan),
        f64::from(area.y + NEW_APP_FIELD_PADDING + 3),
    );
    window.sweep(end, (f64::from(area.x - 20), end.1));
    let selection = editor(&window, NewAppField::Title).selection().unwrap();
    assert_eq!(selection.end, text.len());
    assert!(
        selection.start < shown_start,
        "sweeping past the left edge exposes hidden text"
    );
    window.draw();
}

#[test]
fn a_large_new_app_description_is_kept_whole_and_laid_out_in_slices() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    window.press_key(Keysym::Tab, None);
    let text = format!("{}end", "long pasted description 🦀 ".repeat(100_000));
    window.mutator.insert_new_app_text(&text);
    let form = window.mutator.new_app.as_ref().unwrap();
    assert_eq!(form.description.text(), text);
    assert!(form.error.is_none());
    let area = window.mutator.picker_layout().form.unwrap().description;
    let width = new_app_field_text_width(area, NewAppField::Description);
    assert!(form.description_layout(&window.mutator.font, width).loading);
    while form.description_geometry.borrow().geometry.loading {
        form.description_geometry
            .borrow_mut()
            .advance_permitted(&window.mutator.font, &text, &[], 4096)
            .unwrap();
    }
    assert_eq!(
        form.description_layout(&window.mutator.font, width).lines,
        new_app_description_lines(&window.mutator.font, &text, width)
    );
    assert_eq!(form.description.text(), text);
    for location in [
        NewAppLocation::SeedDesk,
        NewAppLocation::Repository("our-apps".to_owned()),
    ] {
        let opening =
            try_new_app_instruction(&location, "large-app", "Description:", &text, true).unwrap();
        assert_eq!(
            opening,
            new_app_instruction(&location, "large-app", "Description:", &text, true)
        );
        assert!(opening.contains(&text));
    }
}

fn offered(window: &HeadlessMutator) -> Vec<NewAppLocation> {
    window.mutator.new_app.as_ref().unwrap().locations.clone()
}

fn chosen(window: &HeadlessMutator) -> NewAppLocation {
    window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .chosen_location()
        .clone()
}

fn list_open(window: &HeadlessMutator) -> bool {
    window
        .mutator
        .new_app
        .as_ref()
        .unwrap()
        .location_list
        .is_some()
}

fn repository(name: &str) -> NewAppLocation {
    NewAppLocation::Repository(name.to_owned())
}

#[test]
fn new_app_location_offers_an_empty_repository_and_asks_for_the_app_there() {
    use crate::workspace::app_worktrees_tests::AssetRepositoryFixture;

    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let empty = fixture.add("empty-apps", &[]);
    assert!(
        crate::workspace::checkout_git_stdout(
            &empty.clone,
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            "read the clone's commit",
        )
        .is_err(),
        "the repository has not a single commit"
    );
    fixture.add(
        "our-apps",
        &[("hello/seeddesk-app.toml", "id = \"hello\"\n")],
    );
    let mut window = open_form();
    // The press already dispatches the window's loop, which may deliver the
    // configuration's reading with it; only the settled form is asserted.
    window.settle_filesystem();
    assert_eq!(
        offered(&window),
        vec![
            NewAppLocation::SeedDesk,
            repository("empty-apps"),
            repository("our-apps")
        ],
        "every configured repository is offered in the person's order, the empty one included"
    );
    assert_eq!(chosen(&window), NewAppLocation::SeedDesk);

    let form = window.mutator.picker_layout().form.unwrap();
    window.click_area(form.location);
    assert!(list_open(&window), "a press on the box drops its list down");
    window.keep_frame("location-list");
    let list = window.mutator.new_app_location_list_layout().unwrap();
    assert!(
        list.card.y >= form.location.y + form.location.height,
        "the list drops down below its box: {list:?} under {form:?}"
    );
    let row = |window: &HeadlessMutator, index: usize| {
        window
            .mutator
            .new_app_location_list_layout()
            .unwrap()
            .rows
            .into_iter()
            .find(|(candidate, _)| *candidate == index)
            .unwrap()
            .1
    };
    let empty_row = row(&window, 1);
    window.click_area(empty_row);
    assert_eq!(chosen(&window), repository("empty-apps"));
    assert!(!list_open(&window), "choosing a place puts the list away");
    window.keep_frame("repository-chosen");

    // While the list is down, a press anywhere else only puts it away: the
    // description beside it is not entered and nothing else is chosen.
    window.click_area(form.location);
    assert!(list_open(&window));
    let beside = (
        f64::from(form.description.x + form.description.width - 8),
        f64::from(form.description.y + form.description.height / 2),
    );
    assert!(
        !window
            .mutator
            .new_app_location_list_layout()
            .unwrap()
            .card
            .contains(beside.0, beside.1),
        "the press lands beside the list"
    );
    window.click(beside);
    assert!(!list_open(&window));
    assert_eq!(chosen(&window), repository("empty-apps"));
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Location
    );

    window.click_area(form.title);
    window.press_key(Keysym::a, Some("Focus timer"));
    window.press_key(Keysym::Tab, None);
    window.press_key(Keysym::a, Some("Count down\nand ring once."));
    window.click_area(form.create);
    window.settle_filesystem();
    assert!(window.mutator.new_app.is_none());
    assert_eq!(window.mutator.chats.len(), 1);
    let opening = &window.mutator.chats[0].chat.prepared_to_send()[0];
    assert!(
        opening.contains("in the asset repository `empty-apps`")
            && opening.contains("`open_worktree` tool and the repository name `empty-apps`")
            && opening.contains("the directory `focus-timer/` at the top of that worktree"),
        "the opening sends the app to the chosen repository: {opening}"
    );
    assert!(
        !opening.contains("`apps/focus-timer/`"),
        "and not into SeedDesk's own apps: {opening}"
    );
    assert!(
        opening.contains("may not have a single commit yet")
            && opening.contains("`check-app-focus-timer`")
            && opening.contains("`osv-app-focus-timer`"),
        "and says what an empty repository needs beside the app: {opening}"
    );
    assert!(opening.contains("Title: Focus timer"));
    assert!(opening.contains("Description:\nCount down\nand ring once."));
}

#[test]
fn new_app_location_box_is_driven_by_the_keyboard() {
    use seeddesk_asset_repositories::{configuration, RepositoryTrust};

    seeddesk_test_seal::seal_test!();
    let locations = crate::workspace::asset_repository_locations().unwrap();
    for name in ["first", "second", "third"] {
        configuration::add_with_trust(
            &locations,
            &format!("file:///srv/{name}.git"),
            None,
            RepositoryTrust::CoDev,
        )
        .unwrap();
    }
    configuration::add(&locations, "file:///srv/external-only.git", None).unwrap();
    let mut window = open_form();
    window.settle_filesystem();
    assert_eq!(offered(&window).len(), 4);

    shift_key(&mut window, Keysym::Tab);
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Location
    );
    // Shut, the arrows step through the places and stop at either end.
    window.press_key(Keysym::Down, None);
    assert_eq!(chosen(&window), repository("first"));
    window.press_key(Keysym::Up, None);
    window.press_key(Keysym::Up, None);
    assert_eq!(chosen(&window), NewAppLocation::SeedDesk);
    assert!(!list_open(&window));

    // Space drops the list down on the place chosen; the arrows move its
    // highlight without choosing, and Enter chooses rather than creating.
    window.press_key(Keysym::space, Some(" "));
    assert!(list_open(&window));
    window.press_key(Keysym::Down, None);
    window.press_key(Keysym::Down, None);
    assert_eq!(chosen(&window), NewAppLocation::SeedDesk);
    window.press_key(Keysym::End, None);
    window.press_key(Keysym::Return, None);
    assert_eq!(chosen(&window), repository("third"));
    assert!(!list_open(&window));
    assert!(window.mutator.new_app.is_some() && window.mutator.chats.is_empty());

    // Escape gives the list up before the card, which keeps its choice.
    window.press_key(Keysym::space, Some(" "));
    window.press_key(Keysym::Home, None);
    window.press_key(Keysym::Escape, None);
    assert!(!list_open(&window));
    assert_eq!(chosen(&window), repository("third"));
    assert!(window.mutator.new_app.is_some());

    // Tab puts the list away on its way to the title.
    window.press_key(Keysym::space, Some(" "));
    window.press_key(Keysym::Tab, None);
    assert!(!list_open(&window));
    assert_eq!(
        window.mutator.new_app.as_ref().unwrap().focus,
        NewAppField::Title
    );
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.new_app.is_none());
}

#[test]
fn international_new_app_fields_preserve_preedit_source_focus_and_shaped_pointer_affinity() {
    seeddesk_test_seal::seal_test!();
    let mut window = open_form();
    super::international::exercise_form(&mut window, |m| &m.new_app.as_ref().unwrap().title);
    let area = window.mutator.picker_layout().form.unwrap().description;
    window.click((
        f64::from(area.x + NEW_APP_TEXT_INSET),
        f64::from(area.y + NEW_APP_FIELD_PADDING + 3),
    ));
    super::international::exercise_form(&mut window, |m| &m.new_app.as_ref().unwrap().description);
    for field in [NewAppField::Title, NewAppField::Description] {
        let area = window
            .mutator
            .picker_layout()
            .form
            .unwrap()
            .field(field)
            .unwrap();
        let text = editor(&window, field).text();
        let line = window
            .mutator
            .font
            .layout_line(text, new_app_field_text_size());
        let hit = line
            .carets
            .iter()
            .map(|stop| (stop.x, line.hit_test(stop.x)))
            .find(|(_, caret)| caret.affinity == seeddesk_ui::text_layout::Affinity::Trailing)
            .expect("bidi trailing visual stop");
        window.click((
            f64::from(area.x + NEW_APP_TEXT_INSET) + f64::from(hit.0),
            f64::from(area.y + NEW_APP_FIELD_PADDING + 3),
        ));
        assert_eq!(editor(&window, field).caret_position(), hit.1);
    }
}
