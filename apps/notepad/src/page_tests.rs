//! What a rendered Markdown page answers the pointer and the keys with: ticking tasks, opening
//! links, and searching for what is selected on it.
use super::*;
use crate::test_support::{open_viewer, open_window, opened_app};
use crate::Notepad;
use seeddesk_app_window::shell::test::{TestWindow, CTRL};
use seeddesk_app_window::shell::{Application, CursorShape, Keysym};

fn app(window: &TestWindow<Notepad>) -> &App {
    &window.app().app
}

fn front(window: &TestWindow<Notepad>) -> &Tab {
    app(window).active_tab().expect("a tab in front")
}

fn rendered(app: App) -> TestWindow<Notepad> {
    let mut window = open_window(app);
    window.focus(true);
    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    assert!(front(&window).rendering());
    window
}

/// Where one place on the page stands in a window at scale one.
fn on_window(app: &App, layout: &Layout, x: i32, y: i32) -> (f64, f64) {
    let area = layout.page.expect("a page");
    let scroll = app.active_tab().expect("a tab").markdown_scroll.pixels();
    (
        f64::from(area.x + view::PAGE_MARGIN + x),
        f64::from(area.y + view::PAGE_MARGIN + y - scroll),
    )
}

fn word(app: &App, layout: &Layout, text: &str) -> (f64, f64) {
    let page = app.active_tab().and_then(Tab::page).expect("a page");
    let piece = page
        .pieces
        .iter()
        .find(|piece| piece.text == text)
        .unwrap_or_else(|| panic!("{text} is drawn"));
    on_window(
        app,
        layout,
        piece.x + piece.width / 2,
        piece.baseline - piece.size / 3,
    )
}

fn task(window: &TestWindow<Notepad>, index: usize) -> (f64, f64) {
    let (x, y) = front(window).page().expect("a page").tasks[index]
        .rect
        .middle();
    on_window(app(window), &window.app().layout, x as i32, y as i32)
}

fn cursor(window: &TestWindow<Notepad>) -> CursorShape {
    window.app().cursor(window.window())
}

#[test]
fn a_click_ticks_a_task_as_one_step_and_leaves_the_page_where_it_is() {
    let before = "Words to read.\n\n".repeat(60);
    let source = format!("{before}- [ ] **first** task\n- [X] second\n\n{before}");
    let (app_, _scratch, _) = opened_app("tasks", "todo.md", &source);
    let mut window = rendered(app_);
    let y = front(&window).page().unwrap().tasks[0].rect.y;
    let middle = app(&window).page_view / 2;
    window
        .app_mut()
        .app
        .active_tab_mut()
        .unwrap()
        .markdown_scroll = scrolled_to(y - middle);
    window.turn();
    let scroll = front(&window).markdown_scroll.pixels();
    assert!(scroll > 0);

    let (x, y) = task(&window, 0);
    window.move_to(x, y);
    assert_eq!(cursor(&window), CursorShape::Hand);
    window.click(x, y);
    let ticked = source.replace("- [ ]", "- [x]");
    assert_eq!(front(&window).document.text(), ticked);
    assert!(front(&window).rendering());
    assert_eq!(front(&window).markdown_scroll.pixels(), scroll);
    assert!(
        front(&window).last_edit.is_some(),
        "it is kept from a crash"
    );
    assert!(front(&window).document.is_modified());
    let drawn = |window: &TestWindow<Notepad>, label: &str| {
        front(window)
            .page()
            .unwrap()
            .pieces
            .iter()
            .filter(|piece| piece.text == label)
            .count()
    };
    assert_eq!((drawn(&window, "☑"), drawn(&window, "☐")), (2, 0));
    let _ = window.frame();

    let (x, y) = task(&window, 1);
    window.click(x, y);
    assert_eq!(
        front(&window).document.text(),
        ticked.replace("- [X]", "- [ ]")
    );

    window.chord(CTRL, Keysym::z);
    assert_eq!(front(&window).document.text(), ticked);
    window.chord(CTRL, Keysym::z);
    assert_eq!(front(&window).document.text(), source);
    assert!(!front(&window).document.can_undo(), "each was one step");
    assert!(!front(&window).document.is_modified());
    assert!(front(&window).rendering());
    assert_eq!(front(&window).markdown_scroll.pixels(), scroll);
    window.chord(CTRL, Keysym::y);
    assert_eq!(front(&window).document.text(), ticked);

    // Letting go elsewhere, the words of the task, and typing change nothing.
    let (x, y) = task(&window, 0);
    let away = word(app(&window), &window.app().layout, "second");
    window.drag((x, y), away, 3);
    window.click(away.0, away.1);
    window.type_text("q");
    assert_eq!(front(&window).document.text(), ticked);
    window.move_to(away.0, away.1);
    assert_ne!(cursor(&window), CursorShape::Hand);
}

#[test]
fn ticking_a_task_keeps_what_is_selected_and_found_on_the_page() {
    let source = format!("needle\n\n{}- [ ] task\n", "Words.\n\n".repeat(80));
    let (app_, _scratch, _) = opened_app("tasks-find", "todo.md", &source);
    let mut window = rendered(app_);
    window.chord(CTRL, Keysym::f).type_text("needle");
    let selected = front(&window).page_selected();
    assert!(selected.is_some());
    let end = front(&window).page().unwrap().height;
    window
        .app_mut()
        .app
        .active_tab_mut()
        .unwrap()
        .markdown_scroll = scrolled_to(end);
    // The page moved down for the search just now, and takes a press once it has stood a while.
    window.advance(seeddesk_ui::appearance::TARGET_SETTLE * 2);
    let scroll = front(&window).markdown_scroll.pixels();
    let (x, y) = task(&window, 0);
    window.click(x, y);
    assert!(front(&window).document.text().contains("- [x] task"));
    assert_eq!(front(&window).markdown_scroll.pixels(), scroll);
    assert_eq!(front(&window).page_selected(), selected);
    assert_eq!(app(&window).find.matches().len(), 1);
}

#[test]
fn a_task_of_a_text_that_cannot_be_changed_is_not_ticked() {
    let mut window = open_viewer(None);
    window
        .app
        .open_item(snapshot::Item::Text(snapshot::Text {
            name: "todo.md".into(),
            subtitle: "/work/todo.md".into(),
            text: "- [ ] task\n".into(),
            line: None,
        }))
        .unwrap();
    window.focus(true);
    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    let (x, y) = task(&window, 0);
    window.move_to(x, y);
    assert_ne!(cursor(&window), CursorShape::Hand);
    window.click(x, y);
    assert_eq!(front(&window).document.text(), "- [ ] task\n");

    let (app_, _scratch, _) = opened_app("tasks-damaged", "todo.md", "- [ ] task\n");
    let mut window = rendered(app_);
    window.app_mut().app.active_tab_mut().unwrap().content_state = ContentState::Damaged;
    window.turn();
    let (x, y) = task(&window, 0);
    window.move_to(x, y);
    assert_ne!(cursor(&window), CursorShape::Hand);
    window.click(x, y);
    assert_eq!(front(&window).document.text(), "- [ ] task\n");
}

fn opened(app: &mut App) -> Vec<String> {
    app.effects
        .drain(..)
        .filter_map(|effect| match effect {
            Effect::OpenLink(address) => Some(address),
            _ => None,
        })
        .collect()
}

#[test]
fn a_plain_click_on_a_rendered_link_opens_it_and_a_drag_across_it_selects() {
    let (mut app, _scratch, _) = opened_app(
        "plain-click",
        "links.md",
        "Read [the site](https://e.org/a), the [notes](notes.md) or https://bare.example now.\n",
    );
    app.run_command(Command::RenderMarkdown);
    let layout = crate::test_support::measured(&mut app);
    let at = |app: &App, text: &str| word(app, &layout, text);
    let mut time = 1_000;
    let mut click = |app: &mut App, from: (f64, f64), to: (f64, f64), extend: bool| {
        time += 2_000;
        app.pointer_moved(&layout, from.0, from.1);
        app.refresh_link(&layout);
        app.pointer_pressed(&layout, time, extend);
        app.pointer_moved(&layout, to.0, to.1);
        app.refresh_link(&layout);
        app.pointer_released(&layout);
    };
    let (site, notes, bare, read, now) = (
        at(&app, "site"),
        at(&app, "notes"),
        at(&app, "https://bare.example"),
        at(&app, "Read"),
        at(&app, "now."),
    );

    click(&mut app, site, site, false);
    assert_eq!(
        app.link.as_ref().map(|link| link.address.as_str()),
        Some("https://e.org/a"),
        "the link shows without Ctrl"
    );
    assert_eq!(opened(&mut app), ["https://e.org/a"]);
    assert_eq!(app.active_tab().unwrap().page_selected(), None);
    click(&mut app, bare, bare, false);
    assert_eq!(opened(&mut app), ["https://bare.example"]);

    // A drag selects, whether it ends on the link, beyond it, or back where it began.
    let beside = (site.0 + 12.0, site.1);
    for to in [beside, now] {
        click(&mut app, site, to, false);
        assert!(opened(&mut app).is_empty());
        assert!(app.active_tab().unwrap().page_selected().is_some());
    }
    app.pointer_moved(&layout, site.0, site.1);
    app.pointer_pressed(&layout, 90_000, false);
    app.pointer_moved(&layout, now.0, now.1);
    app.pointer_moved(&layout, site.0, site.1);
    app.pointer_released(&layout);
    assert!(opened(&mut app).is_empty());

    // Shift carries a selection on, and the second click of two selects the word.
    click(&mut app, read, read, false);
    click(&mut app, site, site, true);
    assert!(opened(&mut app).is_empty());
    assert!(app.active_tab().unwrap().page_selected().is_some());
    for when in [100_000, 100_100] {
        app.pointer_pressed(&layout, when, false);
        app.pointer_released(&layout);
    }
    assert_eq!(opened(&mut app), ["https://e.org/a"], "and opens it once");
    assert_eq!(app.active_tab().unwrap().page_selected_text(), Some("site"));

    // What is no web page is refused in the same words as with Ctrl.
    click(&mut app, notes, notes, false);
    assert!(opened(&mut app).is_empty());
    assert_eq!(app.link, None);
    assert!(app.status_words().is_trouble());
}

#[test]
fn a_plain_click_asks_before_a_link_that_says_another_address_than_it_leads_to() {
    let (mut app, _scratch, _) = opened_app(
        "plain-click-deceptive",
        "links.md",
        "[https://bank.example](https://evil.example/)\n",
    );
    app.run_command(Command::RenderMarkdown);
    let layout = crate::test_support::measured(&mut app);
    let (x, y) = word(&app, &layout, "https://bank.example");
    crate::test_support::click_at(&mut app, &layout, x, y, 1_000);
    assert!(opened(&mut app).is_empty());
    assert!(matches!(
        &app.modal,
        Some(Modal::Action {
            action: PendingAction::OpenLink(address),
            ..
        }) if address == "https://evil.example/"
    ));
}

#[test]
fn the_pointer_shows_a_rendered_link_without_ctrl_and_one_in_the_text_only_with_it() {
    let (app_, _scratch, _) = opened_app(
        "plain-hover",
        "links.md",
        "[site](https://e.org/a) and words\n",
    );
    let mut window = rendered(app_);
    let (x, y) = word(app(&window), &window.app().layout, "site");
    window.move_to(x, y);
    assert_eq!(cursor(&window), CursorShape::Hand);
    let (x, y) = word(app(&window), &window.app().layout, "words");
    window.move_to(x, y);
    assert_ne!(cursor(&window), CursorShape::Hand);

    window.app_mut().app.run_command(Command::RenderMarkdown);
    window.turn();
    let layout = &window.app().layout;
    let (x, y) = (
        f64::from(layout.text.x + layout.advance * 12),
        f64::from(layout.text.y + layout.line_height / 2),
    );
    window.move_to(x, y);
    assert_ne!(cursor(&window), CursorShape::Hand);
    window.hold(CTRL);
    assert_eq!(cursor(&window), CursorShape::Hand);
}

#[test]
fn find_starts_with_what_is_selected_on_a_rendered_page() {
    let (app_, _scratch, _) = opened_app(
        "page-seed",
        "page.md",
        "# One\n\nThe **bold word** here.\n\nAnother bold word.\n",
    );
    let mut window = rendered(app_);
    let found = front(&window)
        .page()
        .unwrap()
        .text
        .find("bold word")
        .unwrap();
    window
        .app_mut()
        .app
        .active_tab_mut()
        .unwrap()
        .page_selection = Some((found, found + "bold word".len()));
    window.chord(CTRL, Keysym::f);
    assert_eq!(app(&window).find.query(), "bold word");
    assert_eq!(app(&window).find.matches().len(), 2);
    assert_eq!(app(&window).find.current(), Some(found..found + 9));
    assert!(front(&window).rendering());
}

#[test]
fn a_wrapped_line_of_code_is_drawn_whole_and_copied_as_one_line() {
    let line = format!("let words = \"{}\"; // end", "one two ".repeat(40));
    let source = format!(
        "# C#\n\n```rust\n{line}\nfn f() {{}}\n```\n\n- [ ] open\n- [x] done\n\n\
         | Pattern | Means |\n|---|---|\n| `a | b` | one \\| other |\n\n*foo *bar*\n"
    );
    let (app_, _scratch, _) = opened_app("page-code", "page.md", source);
    let mut window = rendered(app_);
    let _ = window.frame();
    let page = front(&window).page().unwrap();
    let start = page.text.find("let words").unwrap();
    let rows: std::collections::BTreeSet<i32> = page
        .pieces
        .iter()
        .filter(|piece| {
            piece
                .at
                .is_some_and(|at| (start..start + line.len()).contains(&at))
        })
        .map(|piece| piece.baseline)
        .collect();
    assert!(rows.len() > 2);
    let edge = |row: i32, last: bool| {
        let pieces = page.pieces.iter().filter(|piece| piece.baseline == row);
        let x = if last {
            pieces.map(|piece| piece.x + piece.width).max().unwrap() + 4
        } else {
            pieces.map(|piece| piece.x).min().unwrap()
        };
        on_window(app(&window), &window.app().layout, x, row - 4)
    };
    let from = edge(*rows.first().unwrap(), false);
    let to = edge(*rows.last().unwrap(), true);
    window.drag(from, to, 4);
    window.chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some(line.as_str()));
}
