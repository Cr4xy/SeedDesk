//! A search result opened in the real Settings window: the page scrolls to the setting and gives it
//! the keyboard, also where the page has not read its rows yet; and text on a page is selected by
//! the first drag over it.
use super::*;
use crate::pages::appearance::app::{Action as AppearanceAction, App, Page as AppearanceTab};
use crate::pages::appearance::AppearancePage;
use crate::shell::{Focus, Navigation};
use crate::test_support::{open_page_window, open_settings_window, page_mut};
use seeddesk_app_services::regional;
use seeddesk_app_window::shell::test::{TestWindow, CTRL};
use seeddesk_control_ui::{form::App as Form, Action, Model, Row, View};
use seeddesk_settings_ui::test_support::german_us as german;
use smithay_client_toolkit::seat::keyboard::Keysym;
use std::sync::mpsc::{self, Receiver, Sender};

/// A form that has only a line of text until its first reading ends, which the test lets it do.
struct Reading {
    may_read: Receiver<()>,
    read: bool,
}

const ROWS: usize = 40;

impl Model for Reading {
    fn view(&self) -> View {
        let mut rows = vec![Row::text(
            "about",
            "The quick brown fox jumps over the lazy dog.",
        )];
        if self.read {
            rows.extend((0..ROWS).map(|index| {
                Row::button(format!("button-{index}"), format!("Button {index}"), true)
            }));
            rows.extend([
                Row::heading(
                    "lookup-heading",
                    crate::localization::text("Look up a time zone"),
                ),
                Row::text("lookup-help", "Shows the date and time once."),
                Row::button("lookup-off", "Not now", false),
                Row::field("lookup-zone", "Zone", ""),
                Row::heading("last-heading", "Last"),
                Row::button("last", "Last button", true),
            ]);
        }
        View {
            title: String::new(),
            rows,
            notice: None,
        }
    }
    fn action(&mut self, _: Action) {}
    fn refresh(&mut self) {
        self.may_read.recv().expect("the test lets the form read");
        self.read = true;
    }
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

struct Open {
    window: TestWindow<Settings>,
    let_read: Sender<()>,
    answered: Receiver<()>,
}

fn open() -> Open {
    let (let_read, may_read) = mpsc::channel();
    let (answer, answered) = mpsc::channel();
    let mut window = open_settings_window(1200, 700, |shell, _| {
        shell.install_page(
            PageId::Time,
            Box::new(form::FormPage::new(
                Text::new().unwrap(),
                "Date & Time",
                Box::new(Reading {
                    may_read,
                    read: false,
                }),
                Box::new(move || {
                    let _ = answer.send(());
                }),
            )),
        );
        let (appearance, _requests) = App::controlled();
        shell.install_page(
            PageId::Appearance,
            Box::new(AppearancePage::from_app(appearance)),
        );
    });
    window.focus(true);
    Open {
        window,
        let_read,
        answered,
    }
}

fn time_form(window: &mut TestWindow<Settings>) -> &mut Form {
    page_mut::<form::FormPage>(window, PageId::Time).controls()
}

/// The rows any part of which shows.
fn shown(form: &Form) -> Vec<String> {
    form.layout()
        .into_iter()
        .map(|(index, _)| form.view.rows[index].id.clone())
        .collect()
}

impl Open {
    fn search(&mut self, typed: &str) {
        assert_eq!(self.window.app().shell.focus, Focus::Search);
        self.window.type_text(typed);
        // Down from the page to the setting under it, which Enter opens.
        self.window.key(Keysym::Down).key(Keysym::Return);
        assert_eq!(self.window.app().shell.selected, PageId::Time);
        assert_eq!(self.window.app().shell.focus, Focus::Page);
    }

    fn finish_reading(&mut self) {
        self.let_read.send(()).unwrap();
        self.answered.recv().expect("the form answers");
        self.window.turn();
    }
}

#[test]
fn a_setting_is_revealed_as_soon_as_a_newly_opened_form_has_read_it() {
    for (preferences, typed) in [
        (regional::Preferences::default(), "look up a time zone"),
        (german(), "Zeitzone nachschlagen"),
    ] {
        regional::with_preferences(&preferences, || {
            let mut page = open();
            page.search(typed);
            assert_eq!(
                time_form(&mut page.window).focus,
                None,
                "nothing is read yet"
            );
            page.finish_reading();
            let form = time_form(&mut page.window);
            assert_eq!(
                form.focus.as_deref(),
                Some("lookup-zone"),
                "the first control under the heading that can be used"
            );
            let shown = shown(form);
            assert!(form.scroll.offset() > 0);
            for row in ["lookup-heading", "lookup-zone"] {
                assert!(shown.iter().any(|id| id == row), "{row}: {shown:?}");
            }
        });
    }
}

#[test]
fn a_form_the_person_is_already_using_stays_where_it_is() {
    let mut page = open();
    page.search("look up a time zone");
    page.window.key(Keysym::Tab);
    page.finish_reading();
    let form = time_form(&mut page.window);
    assert_eq!(form.scroll.offset(), 0);
    assert_eq!(form.focus, None);
}

#[test]
fn the_first_drag_over_a_page_selects_its_text_while_the_search_has_the_keyboard() {
    let mut page = open();
    page.window.app_mut().shell.selected = PageId::Time;
    let _ = page
        .window
        .app_mut()
        .shell
        .tree
        .select(&Navigation::Page(PageId::Time));
    page.window.repaint();
    assert_eq!(page.window.app().shell.focus, Focus::Search);
    let (_, line) = page
        .window
        .shown_lines()
        .into_iter()
        .find(|(text, _)| text.starts_with("The quick"))
        .expect("the page's text is drawn");
    let y = f64::from(line.y + line.height / 2);
    page.window.drag(
        (f64::from(line.x), y),
        (f64::from(line.x + line.width + 4), y),
        6,
    );
    assert_eq!(
        page.window.app().shell.focus,
        Focus::Page,
        "the press took the keyboard out of the search"
    );
    page.window.chord(CTRL, Keysym::c);
    assert_eq!(
        page.window.copied_text().as_deref(),
        Some("The quick brown fox jumps over the lazy dog.")
    );
}

fn appearance(window: &mut TestWindow<Settings>) -> &mut App {
    page_mut::<AppearancePage>(window, PageId::Appearance).app_mut()
}

#[test]
fn appearance_opens_on_its_themes_and_a_picture_to_show_on_its_background() {
    let (themes, _requests) = App::controlled();
    assert_eq!(themes.page, AppearanceTab::Themes);
    let (opened, _bootstraps, _requests) = App::opening(None);
    assert_eq!(opened.page, AppearanceTab::Themes);
    let (picture, _bootstraps, _requests) = App::opening(Some("/pictures/sea.png".into()));
    assert_eq!(picture.page, AppearanceTab::Background);
}

#[test]
fn every_appearance_setting_opens_the_tab_it_is_on() {
    let (model, _requests) = App::controlled();
    let mut window = open_page_window(
        1280,
        800,
        PageId::Appearance,
        Box::new(AppearancePage::from_app(model)),
        true,
    );
    let tabs = page::entry(PageId::Appearance).tabs;
    for (tab, expected) in tabs.iter().zip(AppearanceTab::ALL) {
        for other in AppearanceTab::ALL {
            for setting in std::iter::once(&tab.title).chain(tab.settings) {
                let app = appearance(&mut window);
                app.activate(AppearanceAction::Page(other));
                let before = app.draft.clone();
                let page = window
                    .app_mut()
                    .shell
                    .current()
                    .expect("Appearance is open");
                assert!(page.reveal(setting), "{setting}");
                let app = appearance(&mut window);
                assert_eq!(app.page, expected, "{setting}");
                assert_eq!(app.draft, before, "looking for {setting} changes nothing");
                if tab.settings.contains(setting) {
                    assert!(app.focus.is_some(), "{setting} has the keyboard");
                }
            }
        }
        // As the desktop asks for it: **Change background** is the second.
        window.with(|app, desk| app.show_section(desk, "appearance"));
        assert_eq!(appearance(&mut window).page, AppearanceTab::Themes);
        window.with(|app, desk| app.show_section(desk, tab.section));
        assert_eq!(appearance(&mut window).page, expected, "{}", tab.section);
    }
    assert!(!window
        .app_mut()
        .shell
        .current()
        .expect("Appearance is open")
        .reveal("Volume"));
    // A message being read in full makes way for what was looked for.
    let app = appearance(&mut window);
    app.notice_details = true;
    assert!(app.reveal_setting("Text size"));
    assert!(!app.notice_details);
    assert_eq!(app.focus, Some(AppearanceAction::TextSize));
}

#[test]
fn a_theme_is_under_review_only_until_the_person_leaves_the_repositories() {
    let mut page = open();
    let review = page.window.app().environment.theme_review.clone();
    page.window
        .with(|app, desk| app.show_section(desk, "app-repositories"));
    review.update(|hint| *hint = Some("repository:apps:paper".to_owned()));
    page.window.turn();
    assert!(review.lock().is_some(), "the person is reading it");
    page.window
        .with(|app, desk| app.show_section(desk, "appearance"));
    page.window.turn();
    assert_eq!(*review.lock(), None, "the next visit starts without it");
}
