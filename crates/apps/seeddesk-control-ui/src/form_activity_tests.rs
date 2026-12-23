//! What the form's actor does while nobody looks, what it tells the window, and which keys and
//! wheel turns reach the model.

use super::{
    Action, App, Key, Model, NumberRow, Refreshing, Row, RowKind, Style, Text, UnsavedForm, View,
};
use crate::dropdown::DropdownOption;
use seeddesk_ui::{TextFieldKey, TextFieldModifiers};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PLAIN: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: false,
    alt: false,
    logo: false,
};

/// Everything the actor did, in the order it did it.
#[derive(Debug, PartialEq, Eq)]
enum Did {
    Refreshed,
    Acted,
    /// The actor looked whether something is unsaved, which a hidden form does
    /// on every turn before it decides whether to look at anything else.
    Looked,
    Woke,
}

struct Watched {
    did: Sender<Did>,
    /// Whether the model asks to be refreshed without pause.
    polling: Arc<AtomicBool>,
    unsaved: Arc<AtomicBool>,
    label: Arc<Mutex<String>>,
    looks: bool,
}

impl Model for Watched {
    fn view(&self) -> View {
        View {
            title: "Watched".into(),
            rows: vec![Row::text("state", self.label.lock().unwrap().clone())],
            notice: None,
        }
    }
    fn action(&mut self, _: Action) {
        let _ = self.did.send(Did::Acted);
    }
    /// A save under way is found finished by the first timed look.
    fn refresh(&mut self) {
        if self.polling.load(Ordering::Acquire) {
            self.unsaved.store(false, Ordering::Release);
        }
        let _ = self.did.send(Did::Refreshed);
    }
    fn unsaved(&self) -> Option<UnsavedForm> {
        if self.looks {
            let _ = self.did.send(Did::Looked);
        }
        self.unsaved.load(Ordering::Acquire).then(|| UnsavedForm {
            what: "the test settings".into(),
            save: "save".into(),
        })
    }
    fn refresh_within(&self) -> Option<Duration> {
        self.polling
            .load(Ordering::Acquire)
            .then_some(Duration::ZERO)
    }
}

struct Stage {
    app: App,
    did: Receiver<Did>,
    polling: Arc<AtomicBool>,
    unsaved: Arc<AtomicBool>,
    label: Arc<Mutex<String>>,
}

impl Stage {
    fn open(looks: bool) -> Self {
        let (sender, did) = mpsc::channel();
        let polling = Arc::new(AtomicBool::new(false));
        let unsaved = Arc::new(AtomicBool::new(false));
        let label = Arc::new(Mutex::new("first".to_owned()));
        let woke = sender.clone();
        let app = App::new(
            Text::new().unwrap(),
            "Watched",
            Box::new(Watched {
                did: sender,
                polling: polling.clone(),
                unsaved: unsaved.clone(),
                label: label.clone(),
                looks,
            }),
            Box::new(move || {
                let _ = woke.send(Did::Woke);
            }),
            Style::WINDOW,
        );
        let mut stage = Self {
            app,
            did,
            polling,
            unsaved,
            label,
        };
        stage.until(&Did::Woke);
        stage
    }

    /// Everything done up to and including the next `last`.
    fn until(&mut self, last: &Did) -> Vec<Did> {
        let mut done = Vec::new();
        loop {
            let did = self.did.recv().expect("the actor is running");
            let found = did == *last;
            done.push(did);
            if found {
                return done;
            }
        }
    }

    fn press(&mut self) {
        self.app.send(Action::Edit {
            id: "state".into(),
            value: String::new(),
        });
    }
}

#[test]
fn a_hidden_form_looks_at_nothing_but_still_acts_and_reads_at_once_when_shown_again() {
    let mut stage = Stage::open(true);
    stage.app.set_shown(false);
    stage.polling.store(true, Ordering::Release);

    stage.press();
    stage.until(&Did::Acted);
    stage.until(&Did::Woke);
    // The turn after the answer decides whether to refresh; a visible form
    // with this model would refresh now.
    assert_eq!(stage.until(&Did::Looked), [Did::Looked]);
    stage.press();
    let hidden = stage.until(&Did::Acted);
    assert!(!hidden.contains(&Did::Refreshed), "{hidden:?}");
    assert!(stage.until(&Did::Woke).ends_with(&[Did::Woke]));

    stage.polling.store(false, Ordering::Release);
    stage.app.set_shown(true);
    let shown = stage.until(&Did::Refreshed);
    assert!(!shown.contains(&Did::Acted), "{shown:?}");
}

#[test]
fn showing_a_form_already_shown_reads_nothing_again() {
    let mut stage = Stage::open(false);
    stage.app.set_shown(true);
    stage.press();
    assert_eq!(stage.until(&Did::Acted), [Did::Acted]);
}

/// The window asks about unsaved settings before it closes, whichever page is in view, so a save
/// that finishes while its page is hidden has to be heard.
#[test]
fn a_hidden_form_keeps_looking_while_something_is_unsaved() {
    let mut stage = Stage::open(false);
    stage.unsaved.store(true, Ordering::Release);
    stage.press();
    assert_eq!(stage.until(&Did::Woke), [Did::Acted, Did::Woke]);
    stage.app.poll();
    assert!(stage.app.has_unsaved_settings());

    stage.polling.store(true, Ordering::Release);
    stage.app.set_shown(false);
    assert_eq!(stage.until(&Did::Woke), [Did::Refreshed, Did::Woke]);
    stage.app.poll();
    assert!(!stage.app.has_unsaved_settings());
    // With nothing unsaved it stops looking.
    stage.press();
    assert_eq!(stage.until(&Did::Woke), [Did::Acted, Did::Woke]);
}

#[test]
fn a_refresh_that_finds_nothing_new_wakes_nobody() {
    let mut stage = Stage::open(false);
    stage.app.set_shown(false);
    stage.app.set_shown(true);
    stage.until(&Did::Refreshed);
    // Had the refresh been told to the window, its wake would come first.
    stage.press();
    assert_eq!(stage.until(&Did::Woke), [Did::Acted, Did::Woke]);

    "second".clone_into(&mut stage.label.lock().unwrap());
    stage.app.set_shown(false);
    stage.app.set_shown(true);
    assert_eq!(stage.until(&Did::Woke), [Did::Refreshed, Did::Woke]);
    stage.app.poll();
    assert_eq!(stage.app.view.rows[0].label, "second");
}

struct Files(Vec<PathBuf>);
impl Model for Files {
    fn view(&self) -> View {
        View::default()
    }
    fn action(&mut self, _: Action) {}
    fn refresh(&mut self) {}
    fn followed(&self) -> Vec<PathBuf> {
        self.0.clone()
    }
}

#[test]
fn a_file_named_after_a_refresh_is_read_once_more_and_then_followed() {
    let directory = std::env::temp_dir().join(format!(
        "seeddesk-control-ui-refollow-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let write = |name: &str| {
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt nothing reads the file while the test writes
        // it; what is tested is that a write to it is noticed
        std::fs::write(directory.join(name), "{}").unwrap();
    };
    let now = Instant::now();
    let mut model = Files(vec![directory.join("list")]);
    let mut refreshing = Refreshing::of(&model, now);
    assert!(!refreshing.due(now), "the first refresh reads them all");

    model.0.push(directory.join("entry"));
    refreshing.follow(&model);
    assert_eq!(refreshing.next_wait(now, None), Some(Duration::ZERO));
    assert!(
        refreshing.due(now),
        "it may have changed before it was followed"
    );
    refreshing.follow(&model);
    assert!(!refreshing.due(now), "and only once");
    write("entry");
    assert!(refreshing.due(now), "a later change is noticed");
    write("list");
    assert!(refreshing.due(now), "and so is one to a file kept");

    model.0.pop();
    refreshing.follow(&model);
    write("entry");
    assert!(!refreshing.due(now), "a file no longer named is let go");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn a_page_of_any_length_with_text_of_any_length_is_shown() {
    let (mut app, _actions) = App::detached(vec![Row::text("loading", "Loading…")]);
    let notes = "Fixes a fault while the computer sleeps. ".repeat(400);
    let mut rows: Vec<Row> = (0..700)
        .map(|index| Row::button(format!("row-{index}"), format!("Row {index}"), true))
        .collect();
    rows.insert(0, Row::text("notes", notes.clone()));
    rows.push(Row::button("x".repeat(400), "Last", true).with_action("y".repeat(900)));
    rows.push(Row::dropdown(
        "many",
        "Many",
        (0..2000)
            .map(|index| DropdownOption::new(format!("{index}"), "z".repeat(5000)))
            .take(2)
            .collect(),
        None,
        true,
    ));
    let view = View {
        title: "t".repeat(5000),
        rows,
        notice: Some("n".repeat(5000)),
    };
    assert!(app.rebuild_presentation(view.clone(), None));
    assert_eq!(app.view, view);

    // Every line of the long text and every row after it can be scrolled to.
    let mut seen = std::collections::BTreeSet::new();
    let extent = app.extent();
    for offset in (0..=extent.furthest())
        .step_by(extent.viewport)
        .chain([extent.furthest()])
    {
        app.scroll.set(offset, extent);
        seen.extend(app.layout().into_iter().map(|(index, _)| index));
    }
    assert_eq!(seen.len(), view.rows.len());
    assert!(app.label_height(&app.view.rows[0]) > app.height);
}

fn edits(actions: &Receiver<(u64, Action)>) -> Vec<String> {
    actions
        .try_iter()
        .filter_map(|(_, action)| match action {
            Action::Edit { value, .. } => Some(value),
            Action::Activate { .. } => None,
        })
        .collect()
}

#[test]
fn only_a_key_that_changes_the_text_tells_the_model() {
    let (mut app, actions) = App::detached(vec![
        Row::field("name", "Name", "untitled"),
        Row::number("copies", "Copies", 9, (1, 9), ""),
        Row::button("save", "Save", true),
    ]);
    app.focus = Some("name".into());
    for key in [
        TextFieldKey::Left,
        TextFieldKey::Home,
        TextFieldKey::End,
        TextFieldKey::SelectAll,
    ] {
        assert!(app.key(Key::Field(key), PLAIN, None));
    }
    assert!(
        edits(&actions).is_empty(),
        "the caret moved, the text stays"
    );
    assert!(app.key(Key::Character, PLAIN, Some("a")));
    assert_eq!(edits(&actions), ["untitleda"]);

    app.focus = Some("copies".into());
    assert!(app.key(Key::Field(TextFieldKey::Left), PLAIN, None));
    assert!(app.key(Key::Character, PLAIN, Some("x")), "refused, kept");
    assert!(app.key(Key::Up, PLAIN, None), "already the highest");
    assert!(app.key(Key::Tab(false), PLAIN, None));
    assert_eq!(app.focus.as_deref(), Some("save"));
    assert!(edits(&actions).is_empty());

    app.focus = Some("copies".into());
    assert!(app.key(Key::Down, PLAIN, None));
    assert_eq!(edits(&actions), ["8"]);
}

#[test]
fn the_wheel_steps_only_the_number_that_has_the_keyboard() {
    let (mut app, actions) = App::detached(vec![
        Row::number("first", "First", 5, (1, 9), ""),
        Row::number("second", "Second", 5, (1, 9), ""),
    ]);
    let over = |app: &App, index: usize| {
        let (_, rect) = app.layout()[index];
        let content = app
            .number_layout(&app.view.rows[index], rect)
            .unwrap()
            .content;
        (f64::from(content.centre_x()), f64::from(content.centre_y()))
    };
    let (first, second) = (over(&app, 0), over(&app, 1));
    assert!(
        !app.wheel_number(first.0, first.1, -1),
        "nothing has the keys"
    );
    app.focus = Some("second".into());
    assert!(!app.wheel_number(first.0, first.1, -1));
    assert!(edits(&actions).is_empty());
    assert!(app.wheel_number(second.0, second.1, -1));
    assert_eq!(edits(&actions), ["6"]);
    assert!(matches!(
        app.view.rows[0].kind,
        RowKind::Number(NumberRow { value: 5, .. })
    ));
}

#[test]
fn home_and_end_walk_the_form_except_in_a_line_being_typed() {
    let mut rows = vec![Row::field("name", "Name", "untitled")];
    rows.extend((0..80).map(|index| Row::button(format!("b{index}"), "Button", true)));
    let (mut app, _actions) = App::detached(rows);
    let furthest = app.extent().furthest();
    assert!(furthest > 0);
    app.focus = Some("b0".into());
    assert!(app.key(Key::Field(TextFieldKey::End), PLAIN, None));
    assert_eq!(app.scroll.offset(), furthest);
    assert!(app.key(Key::Field(TextFieldKey::Home), PLAIN, None));
    assert_eq!(app.scroll.offset(), 0);

    app.focus = Some("name".into());
    assert!(app.key(Key::Field(TextFieldKey::Home), PLAIN, None));
    assert_eq!(app.fields["name"].caret(), 0);
    assert!(app.key(Key::Field(TextFieldKey::End), PLAIN, None));
    assert_eq!(app.fields["name"].caret(), "untitled".len());
    assert_eq!(app.scroll.offset(), 0, "the line kept the key");
}

#[test]
fn left_and_right_walk_the_answers_of_the_closing_question() {
    let (mut app, _actions) = App::detached(vec![Row::button("save", "Save", true)]);
    app.rebuild_presentation(
        app.view.clone(),
        Some(UnsavedForm {
            what: "the test settings".into(),
            save: "save".into(),
        }),
    );
    assert!(!app.request_close());
    let focused = |app: &App| app.leaving.question().unwrap().focused();
    let first = focused(&app);
    assert!(app.key(Key::Field(TextFieldKey::Right), PLAIN, None));
    let second = focused(&app);
    assert_ne!(first, second);
    assert!(app.key(Key::Field(TextFieldKey::Left), PLAIN, None));
    assert_eq!(focused(&app), first);
}
