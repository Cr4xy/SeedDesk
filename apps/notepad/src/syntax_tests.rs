//! Choosing what a tab's text is read as: the name in the status line, the list it opens, and
//! what follows from the choice, driven through a real window.
use super::*;
use crate::app::context_menu::ContextMenu;
use crate::highlight::Carry;
use crate::test_support::{
    comparing_app, open_file, open_viewer, open_window, open_window_sized, opened_app,
    with_language, AppearanceGuard,
};
use crate::{inspect, Notepad};
use seeddesk_app_services::regional::Language;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, CTRL_SHIFT};
use seeddesk_app_window::shell::{Application, Keysym};
use seeddesk_ui::appearance::{self, TextSize};

fn focused(app: App) -> TestWindow<Notepad> {
    let mut window = open_window(app);
    window.focus(true);
    window
}

fn app(window: &TestWindow<Notepad>) -> &App {
    &window.app().app
}

fn front(window: &TestWindow<Notepad>) -> &Tab {
    app(window).active_tab().expect("a tab in front")
}

fn menu(window: &TestWindow<Notepad>) -> &ContextMenu {
    app(window).context_menu.as_ref().expect("an open menu")
}

fn named(window: &TestWindow<Notepad>) -> Rect {
    let syntax = window.app().layout.syntax.expect("the syntax is named");
    view::logical(syntax.rect, app(window).scale)
}

fn row_of(window: &TestWindow<Notepad>, label: &str) -> usize {
    menu(window)
        .rows
        .iter()
        .position(|row| row.item().is_some_and(|item| item.label == label))
        .unwrap_or_else(|| panic!("{label} is on the list"))
}

/// The choice marked as the one that stands.
fn current(window: &TestWindow<Notepad>) -> &str {
    let marked: Vec<_> = menu(window)
        .rows
        .iter()
        .filter_map(|row| row.item().filter(|item| item.current))
        .collect();
    assert_eq!(marked.len(), 1, "one choice stands");
    &marked[0].label
}

/// Choose from the list with the keys, opening it as a command does.
fn choose(window: &mut TestWindow<Notepad>, label: &str) {
    window.app_mut().app.run_command(Command::ChooseSyntax);
    window.turn();
    let goal = row_of(window, label);
    for _ in 0..menu(window).rows.len() {
        if menu(window).lit == Some(goal) {
            break;
        }
        window.key(Keysym::Down);
    }
    assert_eq!(menu(window).lit, Some(goal));
    window.key(Keysym::Return);
    assert!(app(window).context_menu.is_none());
}

#[test]
fn a_note_read_as_markdown_can_be_rendered_and_stops_being_when_it_is_read_otherwise() {
    let (app_, _scratch) = App::scratch("syntax-note");
    let mut window = focused(app_);
    window.type_text("# Title");
    assert_eq!(front(&window).syntax(), Syntax::Plain);
    assert!(!app(&window).command_enabled(Command::RenderMarkdown));
    window.chord(CTRL_SHIFT, Keysym::M);
    assert!(!front(&window).render_markdown);

    choose(&mut window, "Markdown");
    assert_eq!(front(&window).syntax_override, Some(Syntax::Markdown));
    assert!(app(&window).command_enabled(Command::RenderMarkdown));
    assert!(app(&window).command_on_toolbar(Command::RenderMarkdown));
    window.chord(CTRL_SHIFT, Keysym::M);
    assert!(front(&window).rendering());
    assert_eq!(front(&window).page().unwrap().text, "Title\n");

    choose(&mut window, "Rust");
    assert!(!front(&window).rendering() && !front(&window).render_markdown);
    assert!(window.app().layout.page.is_none());
    assert!(!app(&window).command_on_toolbar(Command::RenderMarkdown));
    choose(&mut window, "Markdown");
    assert!(!front(&window).rendering(), "it is shown as text again");

    choose(&mut window, "Automatic (Plain text)");
    assert_eq!(front(&window).syntax_override, None);
    assert_eq!(front(&window).syntax(), Syntax::Plain);
    assert_eq!(front(&window).document.text(), "# Title");
}

#[test]
fn rendering_markdown_has_a_key_no_other_command_answers() {
    use seeddesk_app_documents::commands::Shortcut;
    let (app_, _scratch, _) = opened_app("syntax-shortcut", "page.md", "# Title");
    let key = Shortcut::letter('m').ctrl().shift();
    let table = app_.window_commands();
    let answering: Vec<u32> = table
        .commands
        .iter()
        .filter(|entry| entry.shortcuts.contains(&key))
        .map(|entry| entry.action)
        .collect();
    assert_eq!(answering, [Command::RenderMarkdown as u32]);
}

#[test]
fn the_choice_belongs_to_its_tab_and_decides_colours_and_line_comments() {
    let (mut app_, scratch, _) = opened_app("syntax-tab", "one.txt", "/* a\nb */ select");
    open_file(&mut app_, &scratch, "two.rs", "fn main() {}");
    let mut window = focused(app_);
    choose(&mut window, "Go");
    window.chord(CTRL, Keysym::slash);
    window.app_mut().app.run_command(Command::PreviousTab);
    window.turn();
    assert_eq!(front(&window).syntax(), Syntax::Plain);
    assert!(!app(&window).command_enabled(Command::ToggleLineComment));
    for (label, commented) in [
        ("TypeScript", "// /* a\nb */ select"),
        ("Go", "// /* a\nb */ select"),
        ("SQL", "-- /* a\nb */ select"),
        ("Python", "# /* a\nb */ select"),
    ] {
        choose(&mut window, label);
        window.chord(CTRL, Keysym::slash);
        assert_eq!(front(&window).document.text(), commented, "{label}");
        window.chord(CTRL, Keysym::z);
        assert_eq!(front(&window).document.text(), "/* a\nb */ select");
    }
    choose(&mut window, "CSS");
    assert!(!app(&window).command_enabled(Command::ToggleLineComment));

    let carry = |window: &TestWindow<Notepad>| {
        let tab = front(window);
        let (syntax, carry) = tab
            .carries
            .borrow_mut()
            .at(&tab.document, tab.syntax(), 1, None);
        (syntax, carry)
    };
    choose(&mut window, "SQL");
    assert_eq!(carry(&window), (Syntax::Sql, Carry::BlockComment(1)));
    choose(&mut window, "Python");
    assert_eq!(carry(&window), (Syntax::Python, Carry::Nothing));
}

#[test]
fn the_list_opens_from_the_status_line_and_answers_the_pointer() {
    let (app_, _scratch, _) = opened_app("syntax-pointer", "main.rs", "fn main() {}");
    let mut window = focused(app_);
    let (x, y) = named(&window).middle();
    window.hover(named(&window));
    assert_eq!(
        app(&window).hovered_button_state(),
        Some(ButtonState::Hovered)
    );
    window.click(x, y);
    assert_eq!(current(&window), "Automatic (Rust)");
    let rows = &menu(&window).rows;
    assert!(rows[0].item().is_some() && rows[1].item().is_none());
    let listed: Vec<&str> = rows[2..]
        .iter()
        .map(|row| row.item().unwrap().label.as_str())
        .collect();
    let names: Vec<&str> = Syntax::ALL.iter().map(|syntax| syntax.name()).collect();
    assert_eq!(listed, names);
    let placed = window.app().layout.menu.clone().unwrap();
    assert!(
        placed.panel.bottom() <= named(&window).y,
        "the list leaves what opened it in sight"
    );

    // Pressing the name again puts the list away.
    window.click(x, y);
    assert!(app(&window).context_menu.is_none());

    window.click(x, y);
    let toml = row_of(&window, "TOML");
    window.key(Keysym::End);
    let area = window.app().layout.menu.as_ref().unwrap().rows[toml];
    window.click_in(area);
    assert_eq!(front(&window).syntax(), Syntax::Toml);
    assert_eq!(window.app().layout.syntax.unwrap().name, "TOML");

    // The list opens on what was chosen, in sight however long it is.
    window.click(x, y);
    assert_eq!(current(&window), "TOML");
    assert_eq!(menu(&window).lit, Some(toml));
    assert!(!window.app().layout.menu.as_ref().unwrap().rows[toml].is_empty());
    window.key(Keysym::Escape);
    assert!(app(&window).context_menu.is_none());
    assert_eq!(front(&window).syntax(), Syntax::Toml);
    let _ = window.frame();
}

#[test]
fn the_name_and_the_list_are_described_and_the_description_changes_with_them() {
    let (app_, _scratch, _) = opened_app("syntax-described", "main.rs", "fn main() {}");
    let mut window = focused(app_);
    let revision = |window: &TestWindow<Notepad>| {
        window
            .app()
            .accessibility_controls_revision(window.window())
    };
    let before = revision(&window);
    assert!(before.is_some());
    let (x, y) = named(&window).middle();
    let said = window.inspect(x, y).expect("the name answers");
    let node = said["nodes"].as_array().unwrap().last().unwrap();
    assert_eq!(node["role"], "button");
    assert_eq!(node["label"], "Rust — Choose syntax…");
    let inventory = inspect::inventory(&window.app().app, &window.app().layout, 256);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Rust — Choose syntax…" && node.interaction.supports_press));

    window.click(x, y);
    assert_eq!(revision(&window), None, "an open list is described afresh");
    let inventory = inspect::inventory(&window.app().app, &window.app().layout, 256);
    let chosen: Vec<&str> = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "menu-item" && node.interaction.selected == Some(true))
        .map(|node| node.label.as_str())
        .collect();
    assert_eq!(chosen, ["Automatic (Rust)"]);
    let first = window.app().layout.menu.as_ref().unwrap().rows[0];
    let (x, y) = first.middle();
    let said = window.inspect(x, y).expect("the list answers");
    let nodes = said["nodes"].as_array().unwrap();
    assert_eq!(nodes[nodes.len() - 2]["label"], "Syntax of the text");
    assert_eq!(nodes[nodes.len() - 1]["label"], "Automatic (Rust)");

    window.key(Keysym::Escape);
    assert_eq!(revision(&window), before);
    choose(&mut window, "Go");
    assert!(revision(&window).is_some() && revision(&window) != before);
}

#[test]
fn text_that_cannot_be_changed_can_be_read_as_another_language_and_pictures_have_none() {
    let mut window = open_viewer(None);
    window
        .app
        .open_item(snapshot::Item::Text(snapshot::Text {
            name: "words".into(),
            subtitle: "/work/words".into(),
            text: "# Title\n".into(),
            line: None,
        }))
        .unwrap();
    window.focus(true);
    choose(&mut window, "Markdown");
    window.chord(CTRL_SHIFT, Keysym::M);
    assert!(front(&window).rendering());

    let (app_, _scratch, _) = comparing_app("syntax-compared", "a.txt", "one\n", "two\n");
    let mut window = focused(app_);
    choose(&mut window, "Markdown");
    assert_eq!(front(&window).syntax(), Syntax::Markdown);
    assert!(!app(&window).command_enabled(Command::RenderMarkdown));
    assert!(front(&window).comparison.is_some());

    let (mut app_, _scratch) = App::scratch("syntax-none");
    app_.tabs.clear();
    assert!(!app_.command_enabled(Command::ChooseSyntax));
    let layout = crate::test_support::measured(&mut app_);
    assert!(layout.syntax.is_none());
}

#[test]
fn the_name_stands_whole_beside_the_status_at_every_size_and_language() {
    let _appearance = AppearanceGuard::new();
    for language in [Language::English, Language::German] {
        with_language(language, || {
            for (width, height, scale) in [(420, 300, 1), (960, 680, 1), (420, 300, 2)] {
                for size in [
                    appearance::current().preferences.text_size,
                    TextSize::LARGEST,
                ] {
                    let name = format!("{}.txt", "a-long-name-".repeat(12));
                    let (app_, _scratch, _) = opened_app("syntax-sizes", &name, "text");
                    let mut window = open_window_sized(app_, width, height);
                    let mut look = appearance::current();
                    look.preferences.text_size = size;
                    window.change_appearance(look).focus(true);
                    window.set_scale(scale);
                    for syntax in [
                        Syntax::Plain,
                        Syntax::Comments,
                        Syntax::Settings,
                        Syntax::JavaScript,
                    ] {
                        window.app_mut().app.choose_syntax(Some(syntax));
                        window
                            .app_mut()
                            .app
                            .report("Something happened. ".repeat(20));
                        window.turn();
                        let layout = &window.app().layout;
                        let shown = layout.syntax.unwrap();
                        let needed = window
                            .app()
                            .fonts
                            .text
                            .measure(shown.name, seeddesk_app_widgets::theme::small_text_size());
                        assert!(needed + 8 <= shown.rect.width / scale, "{}", shown.name);
                        let bar = layout.status.area;
                        assert!(shown.rect.y >= bar.y && shown.rect.bottom() <= bar.bottom());
                        assert!(shown.rect.right() <= bar.right());
                        for other in [layout.status.message, layout.status.detail] {
                            assert!(
                                other.is_empty() || other.right() <= shown.rect.x,
                                "{} at {width}: {other:?}",
                                shown.name
                            );
                        }
                    }
                    window.app_mut().app.run_command(Command::ChooseSyntax);
                    window.turn();
                    let placed = window.app().layout.menu.clone().unwrap();
                    assert!(placed.panel.x >= 0 && placed.panel.right() <= width);
                    assert!(placed.panel.y >= 0 && placed.panel.bottom() <= named(&window).y);
                    let lit = menu(&window).lit.unwrap();
                    assert!(!placed.rows[lit].is_empty(), "the choice is in sight");
                    let _ = window.frame();
                }
            }
        });
    }
}

#[test]
fn a_running_text_command_s_cancel_stands_beside_the_name() {
    let (mut app_, _scratch, _) = opened_app("syntax-cancel", "a.txt", "one two");
    app_.run_command(Command::CountWordsInFile);
    assert!(app_.authoring_pending());
    let layout = crate::test_support::measured(&mut app_);
    let (cancel, syntax) = (layout.cancel_tool.unwrap(), layout.syntax.unwrap());
    assert!(cancel.right() <= syntax.rect.x);
    for other in [layout.status.message, layout.status.detail] {
        assert!(other.is_empty() || other.right() <= cancel.x);
    }
}
