use super::*;
use crate::test_support::{
    at, chose_file as chose, finish_scripted_save, hold_work, moved, named,
    offered_clipboard_image as offered, plain_floating, plain_recovery_copy, publish_external,
    started_app, AppearanceGuard, HeldWork, BLUE, RED,
};
use seeddesk_app_services::file_question;
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_window::shell::{CursorShape, BTN_MIDDLE};
use seeddesk_ui::TextFieldModifiers;

const TIP_DELAY_MS: u64 = tooltip::DELAY.as_millis() as u64;

#[track_caller]
pub(super) fn app() -> App {
    let mut app = started_app();
    app.save_script = Some(app.document.script_saves_for_test());
    app.region_work.executor = Some(Box::new(|job| {
        let (send, receive) = std::sync::mpsc::channel();
        send.send(work_region(job)).unwrap();
        receive
    }));
    app.image_work.executor = Some(Box::new(|job| {
        let (send, receive) = std::sync::mpsc::channel();
        send.send(work_image(job)).unwrap();
        receive
    }));
    app.reads.executor =
        Box::new(|job| seeddesk_app_storage::saved::ReadTask::ready(Ok(read_picture(job))));
    app
}

#[test]
fn a_delayed_save_keeps_new_edits_and_cannot_close_the_later_picture() {
    let scratch = Directory::new("paint-delayed-save");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let script = app.save_script.take().unwrap();
    app.document.opened(&path);
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let first = app.image.clone();
    app.run(Command::Save);
    let resolve = script.take_resolution().unwrap();
    resolve.finish(Ok(path.clone()));
    app.tick(0);
    let write = script.take_write().unwrap();
    app.settings.colour = BLUE;
    click(&mut app, 80, 80);
    let latest = app.image.clone();
    app.request_close();
    app.key(&named(Key::Enter));
    assert!(
        script.take_write().is_none(),
        "one destination has one writer"
    );
    write.finish();
    app.tick(0);
    assert!(app.document.unsaved());
    assert!(!app.effects.contains(&Effect::Exit));
    assert_eq!(formats::read(&path).unwrap(), first);
    if let Some(resolve) = script.take_resolution() {
        resolve.finish(Ok(path.clone()));
        app.tick(0);
    }
    let write = script.take_write().unwrap();
    write.finish();
    app.tick(0);
    assert_eq!(formats::read(&path).unwrap(), latest);
    assert_eq!(app.effects, [Effect::Exit]);
    assert!(!app.document.unsaved());
}
#[test]
fn a_later_save_from_another_window_stays_and_this_picture_stays_unsaved() {
    use seeddesk_app_documents::document::save_order::{Owner, Service};
    let scratch = Directory::new("paint-superseded-save");
    let owner = Owner::open(&scratch.path.join("order")).unwrap();
    let path = scratch.path.join("picture.png");
    let mut app = app();
    app.document = Flow::new(document_kind()).with_save_order(Service::from_owner(owner.clone()));
    app.save_script = None;
    app.document.opened(&path);
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    // The picture is still being resized when Save is chosen, so its
    // snapshot is written only after the other window has published.
    let held = hold_work(&mut app.image_work);
    app.resize_to(40, 30);
    assert!(!app.save_waiting());
    app.run(Command::Save);
    assert!(!app.document.saving());
    assert!(
        app.save_waiting(),
        "Save shows it is busy behind the resize"
    );
    let newer = Image::new(2, 1, BLUE).unwrap();
    publish_external(&owner, &path, &formats::encode(&newer).unwrap());
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_image(job)).unwrap();
    app.tick(0);
    for saved in app.document.finish_saves_for_test() {
        app.report_save(saved);
    }
    assert_eq!(formats::read(&path).unwrap(), newer);
    assert!(!app.save_waiting());
    assert!(app.document.unsaved() && app.has_unsaved_work());
    assert!(app.status.is_trouble());
    assert!(
        app.status.text().contains("Another window saved"),
        "{}",
        app.status.text()
    );
    // Saving again is a later save, and replaces the other window's.
    let mine = app.image.clone();
    app.run(Command::Save);
    for saved in app.document.finish_saves_for_test() {
        app.report_save(saved);
    }
    assert_eq!(formats::read(&path).unwrap(), mine);
    assert!(!app.document.unsaved());
    assert!(!app.status.is_trouble());
}

#[test]
fn a_recovery_copy_that_cannot_be_written_is_said_and_not_hidden() {
    let scratch = Directory::new("paint-recovery-trouble");
    // Copies are kept below a file, where no directory can be made.
    let blocked = scratch.path.join("a-file");
    seeddesk_atomic_file::write(&blocked, b"kept").unwrap();
    let mut app = app();
    app.document = Flow::keeping(
        document_kind(),
        document::Recent::unkept(),
        document::Autosave::in_directory(Some(blocked.join("unsaved"))),
    );
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let drawn = app.image.clone();
    app.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
    app.document.flush();
    // Something said on the same turn does not hide it.
    app.report("Pasted a picture");
    app.tick(0);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(!app.status.text().is_empty());
    assert!(app.image == drawn && app.document.unsaved());
    assert_eq!(std::fs::read(&blocked).unwrap(), b"kept");
    let retry = Command::RetryRecovery as u32;
    assert!(app.window_commands().get(retry).is_some_and(|c| c.enabled));
    assert!(app.run_window_command(retry));
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert!(!app.enabled(Command::RetryRecovery));
    app.document.flush();
    app.tick(0);
    assert!(app.status.is_trouble(), "{}", app.status.text());
    assert!(app.enabled(Command::RetryRecovery));
    app.document.set_unsaved(false, Instant::now());
    app.run(Command::New);
    assert!(!app.enabled(Command::RetryRecovery));
}

#[test]
fn an_open_reads_what_its_storage_reached_and_a_superseded_one_stops() {
    let scratch = Directory::new("paint-read-reached");
    let reached = scratch.path.join("reached.png");
    let picture = Image::new(3, 2, RED).unwrap();
    seeddesk_atomic_file::write(&reached, formats::encode(&picture).unwrap()).unwrap();
    let chosen = scratch.path.join("chosen.png");
    let mut app = app();
    let job = |app: &mut App, path: &Path| ReadJob {
        path: path.to_owned(),
        receipt: app.document.begin_read(),
    };
    // The bytes come from what was reached; the name stays the chosen one.
    let read = read_picture_at(job(&mut app, &chosen), &reached, || false);
    assert!(read.result.unwrap() == picture);
    assert_eq!(read.path, chosen);
    // A failure names the person's file, never the name admission held.
    let read = read_picture_at(job(&mut app, &chosen), &scratch.path, || false);
    assert!(read.result.unwrap_err().render().contains("chosen.png"));
    // A read the window moved on from reads nothing and asks nothing.
    let gone = scratch.path.join("gone.png");
    let read = read_picture_at(job(&mut app, &gone), &reached, || true);
    assert!(read.result.is_err());
    assert!(!read.missing);
    let read = read_picture_at(job(&mut app, &gone), &gone, || false);
    assert!(
        read.missing,
        "a current failure still says the file is gone"
    );
    // Whether it is missing is asked only of what was reached: a chosen
    // name that now stands for nothing, or for something else, is not
    // looked at.
    let read = read_picture_at(job(&mut app, &gone), &scratch.path, || false);
    assert!(read.result.is_err());
    assert!(!read.missing, "the chosen path was never probed");
    let read = read_picture_at(job(&mut app, &reached), &gone, || false);
    assert!(read.missing, "only the reached name decides");
    // Moving on while the picture is being read stops it there.
    let asked = std::cell::Cell::new(0);
    let read = read_picture_at(job(&mut app, &chosen), &reached, || {
        asked.set(asked.get() + 1);
        asked.get() > 1
    });
    assert!(read.result.is_err());
    assert!(!read.missing);
    assert!(asked.get() >= 2, "the read itself asked again");
}

fn following(scratch: &Directory, first: &Image) -> (App, PathBuf, u64) {
    let path = scratch.path.join("shared.png");
    seeddesk_atomic_file::write(&path, formats::encode(first).unwrap()).unwrap();
    let mut app = app();
    app.image = first.clone();
    app.document.opened(&path);
    app.tick(0);
    let (followed, generation) = app.take_follow_request().unwrap();
    assert_eq!(followed.as_deref(), Some(path.as_path()));
    (app, path, generation)
}

#[test]
fn a_clean_window_shows_what_another_program_saved_and_keeps_its_view() {
    use crate::follow::Heard;
    let scratch = Directory::new("paint-refresh");
    let first = Image::new(6, 4, RED).unwrap();
    let (mut app, path, generation) = following(&scratch, &first);
    app.image.set(0, 0, BLUE);
    app.image.set(1, 0, BLUE);
    app.image.set(0, 1, BLUE);
    app.choose_tool(Tool::Select);
    app.settings.selecting = Selecting::Shape;
    click(&mut app, 0, 0);
    let mask = app.shape.clone().expect("a shape is chosen");
    let selection = app.selection;
    app.image = first.clone();
    let newer = Image::new(6, 4, BLUE).unwrap();
    seeddesk_atomic_file::write(&path, formats::encode(&newer).unwrap()).unwrap();
    app.file_heard(Heard::Changed {
        generation: generation.wrapping_sub(1),
    });
    assert!(app.image == first, "a file followed before says nothing");
    app.file_heard(Heard::Changed { generation });
    assert!(app.image == newer);
    assert!(!app.document.unsaved());
    assert_eq!(app.selection, selection);
    assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &mask));
    // The same pixels again, as a window's own save sounds, change nothing.
    let steps = app.history.undo_steps();
    app.file_heard(Heard::Changed { generation });
    assert_eq!(app.history.undo_steps(), steps);
    app.choose_tool(Tool::Brush);
    app.settings.colour = RED;
    click(&mut app, 2, 2);
    let drawn = app.image.clone();
    seeddesk_atomic_file::write(&path, formats::encode(&first).unwrap()).unwrap();
    app.file_heard(Heard::Changed { generation });
    assert!(app.image == drawn);
    app.file_heard(Heard::Trouble {
        generation,
        reason: "no watches left".into(),
    });
    assert!(app.status.is_trouble());
}

#[test]
fn a_reread_held_while_an_edit_begins_cannot_replace_it() {
    use crate::follow::Heard;
    let scratch = Directory::new("paint-refresh-held");
    let first = Image::new(6, 4, RED).unwrap();
    let (mut app, path, generation) = following(&scratch, &first);
    let held = hold_work(&mut app.refresh_work);
    seeddesk_atomic_file::write(
        &path,
        formats::encode(&Image::new(6, 4, BLUE).unwrap()).unwrap(),
    )
    .unwrap();
    app.file_heard(Heard::Changed { generation });
    app.settings.colour = BLUE;
    click(&mut app, 2, 2);
    let drawn = app.image.clone();
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_refresh(job)).unwrap();
    app.tick(0);
    assert!(app.image == drawn);
    assert!(app.document.unsaved());
}

#[test]
fn a_clean_save_reads_its_file_first_and_never_writes_older_pixels() {
    let scratch = Directory::new("paint-clean-save");
    let first = Image::new(6, 4, RED).unwrap();
    // Nobody heard of the other window's save yet.
    let (mut app, path, _) = following(&scratch, &first);
    let newer = Image::new(6, 4, BLUE).unwrap();
    seeddesk_atomic_file::write(&path, formats::encode(&newer).unwrap()).unwrap();
    app.run(Command::Save);
    app.tick(0);
    assert!(app.image == newer);
    assert_eq!(formats::read(&path).unwrap(), newer);
    assert!(!app.document.unsaved());
    seeddesk_atomic_file::write(&path, b"not a picture").unwrap();
    app.run(Command::Save);
    app.tick(0);
    assert!(app.status.is_trouble());
    assert_eq!(std::fs::read(&path).unwrap(), b"not a picture");
    std::fs::remove_file(&path).unwrap();
    app.run(Command::Save);
    app.tick(0);
    assert_eq!(formats::read(&path).unwrap(), newer);
    // An edit made while the file is read is what gets saved.
    let held = hold_work(&mut app.refresh_work);
    app.run(Command::Save);
    assert!(app.save_waiting());
    app.settings.colour = RED;
    click(&mut app, 2, 2);
    let drawn = app.image.clone();
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_refresh(job)).unwrap();
    app.tick(0);
    assert_eq!(formats::read(&path).unwrap(), drawn);
    assert!(!app.save_waiting());
}

#[test]
fn a_failed_save_keeps_the_picture_and_retry_writes_the_latest_snapshot() {
    let scratch = Directory::new("paint-failed-save");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let script = app.save_script.take().unwrap();
    app.document.opened(&path);
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    app.run(Command::Save);
    let resolve = script.take_resolution().unwrap();
    resolve.finish(Ok(path.clone()));
    app.tick(0);
    script
        .take_write()
        .unwrap()
        .finish_with(Err("storage unavailable".into()));
    app.tick(0);
    assert!(app.document.unsaved());
    assert!(app.status.text().contains("storage unavailable"));
    app.settings.colour = BLUE;
    click(&mut app, 60, 60);
    let latest = app.image.clone();
    app.run(Command::Save);
    finish_scripted_save(&script, &mut app, &path);
    assert_eq!(formats::read(&path).unwrap(), latest);
    assert!(!app.document.unsaved());
}

pub(super) fn file_explorer() -> (
    Rc<std::cell::RefCell<Vec<file_question::Question>>>,
    file_question::stand_in::Guard,
) {
    let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let kept = Rc::clone(&asked);
    let guard = file_question::stand_in::answering(move |question| {
        kept.borrow_mut().push(question.clone());
        None
    });
    (asked, guard)
}

fn answer(app: &mut App, answer: file_question::Answer) {
    assert!(
        file_question::stand_in::answer_waiting(answer),
        "File Explorer was asked"
    );
    app.tick(0);
}

#[test]
fn regional_zoom_notice_keeps_the_picture_and_scale() {
    use seeddesk_app_services::regional::{self, Preferences, Region};
    for (region, shown) in [
        (Region::Germany, "Showing at 1.800%"),
        (Region::UnitedStates, "Showing at 1,800%"),
    ] {
        regional::with_preferences(
            &Preferences {
                region: Some(region),
                ..Preferences::default()
            },
            || {
                let mut app = app();
                let size = (app.image.width(), app.image.height());
                app.show_at(15.0);
                app.run(Command::ZoomIn);
                assert_eq!(app.status.text(), shown);
                assert_eq!(app.placement().percent(), 1800);
                assert_eq!((app.image.width(), app.image.height()), size);
            },
        );
    }
}

fn middle(app: &App) -> (f64, f64) {
    let placement = app.placement();
    placement.window_point(
        f64::from(app.image.width()) / 2.0,
        f64::from(app.image.height()) / 2.0,
    )
}

fn motion() -> PointerEventKind {
    PointerEventKind::Motion { time: 0 }
}

fn button_down(button: u32) -> PointerEventKind {
    PointerEventKind::Press {
        time: 0,
        button,
        serial: 0,
    }
}

fn button_up(button: u32) -> PointerEventKind {
    PointerEventKind::Release {
        time: 0,
        button,
        serial: 0,
    }
}

fn wheel(across: i32, down: i32) -> PointerEventKind {
    let mut kind = PointerEventKind::Axis {
        time: 0,
        horizontal: Default::default(),
        vertical: Default::default(),
        source: None,
    };
    if let PointerEventKind::Axis {
        horizontal,
        vertical,
        ..
    } = &mut kind
    {
        horizontal.discrete = across;
        vertical.discrete = down;
    }
    kind
}

fn fingers(across: f64, down: f64) -> PointerEventKind {
    let mut kind = wheel(0, 0);
    if let PointerEventKind::Axis {
        horizontal,
        vertical,
        ..
    } = &mut kind
    {
        horizontal.absolute = across;
        vertical.absolute = down;
    }
    kind
}

fn no_modifiers() -> TextFieldModifiers {
    TextFieldModifiers::default()
}

fn with_control() -> TextFieldModifiers {
    TextFieldModifiers {
        control: true,
        ..TextFieldModifiers::default()
    }
}

fn event_at(app: &mut App, point: (f64, f64), kind: &PointerEventKind) {
    app.pointer_event(point, kind, no_modifiers());
}

pub(super) fn press_at(app: &mut App, point: (f64, f64)) {
    event_at(app, point, &motion());
    event_at(app, point, &button_down(BTN_LEFT));
}

pub(super) fn release_at(app: &mut App, point: (f64, f64)) {
    event_at(app, point, &motion());
    event_at(app, point, &button_up(BTN_LEFT));
}

fn click_at(app: &mut App, point: (f64, f64)) {
    press_at(app, point);
    release_at(app, point);
}

fn press(app: &mut App, x: i32, y: i32) {
    let point = at(app, x, y);
    press_at(app, point);
}

fn release(app: &mut App, x: i32, y: i32) {
    let point = at(app, x, y);
    release_at(app, point);
}

pub(super) fn click(app: &mut App, x: i32, y: i32) {
    press(app, x, y);
    release(app, x, y);
}

pub(super) fn key(letter: char, control: bool) -> KeyPress {
    KeyPress {
        letter: Some(letter),
        text: Some(letter.to_string()),
        modifiers: TextFieldModifiers {
            control,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    }
}

/// Test keyboard routing keys through shared field `Input` before passing unhandled keys to
/// `App`, matching shell routing.
struct Keyboard {
    fields: Input,
    text: crate::text::Text,
}

impl Keyboard {
    fn new(app: &mut App) -> Self {
        let text = crate::text::Text::new().expect("a font");
        let mut fields = Input::new(seeddesk_app_widgets::field_input::Clipboard::default());
        fields.focus(&mut FieldHost { app, text: &text }, true);
        Self { fields, text }
    }

    fn press(&mut self, app: &mut App, keysym: u32, typed: Option<&str>, control: bool) {
        let modifiers = TextFieldModifiers {
            control,
            ..TextFieldModifiers::default()
        };
        let press = KeyPress::read(keysym, typed, modifiers);
        if app.lettering_key(&press) {
            return;
        }
        let host = &mut FieldHost {
            app: &mut *app,
            text: &self.text,
        };
        if !self.fields.key(host, keysym, typed, modifiers) {
            app.key(&press);
        }
    }

    fn type_in(&mut self, app: &mut App, words: &str) {
        for typed in words.chars() {
            let typed = typed.to_string();
            let keysym = Key::Character.keysym(Some(&typed));
            self.press(app, keysym, Some(&typed), false);
        }
    }
}

const BACKSPACE: u32 = 0xff08;
const ENTER: u32 = 0xff0d;
const TAB: u32 = 0xff09;
const ESCAPE: u32 = 0xff1b;

#[test]
fn a_new_window_holds_an_empty_picture_and_says_so() {
    let app = app();
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
    assert_eq!(app.image.pixel(10, 10), image::WHITE);
    assert!(!app.has_unsaved_work() && !app.can_undo() && !app.can_redo());
    assert_eq!(app.window_title(), "Untitled \u{2014} Paint");
    assert_eq!(app.tool, Tool::Brush);
}

#[test]
fn document_confirmation_commands_follow_the_shared_question() {
    use seeddesk_app_documents::commands::DOCUMENT_COMMAND_START;
    let (_, _explorer) = file_explorer();
    let mut app = app();
    click(&mut app, 30, 30);
    let changed = app.image.clone();
    app.request_close();
    let enter = named(Key::Enter);
    let action = app.window_commands().matching_press(&enter).unwrap().action;
    assert_eq!(action, DOCUMENT_COMMAND_START + 2);
    assert_eq!(app.window_commands().get(action).unwrap().name, "Save");
    assert!(app.run_window_command(action));
    assert!(app.choosing(), "File Explorer asks where");
    assert_eq!(app.image, changed);
    assert!(!app.effects.contains(&Effect::Exit));
    answer(&mut app, file_question::Answer::Cancelled);
    assert!(!app.document.standing());
    app.request_close();
    assert!(app.run_window_command(DOCUMENT_COMMAND_START));
    assert!(app.effects.contains(&Effect::Exit));
}

#[test]
fn dragging_with_the_brush_draws_and_one_undo_takes_the_whole_stroke_back() {
    let mut app = app();
    app.settings.colour = RED;
    let before = app.image.clone();
    press(&mut app, 100, 100);
    moved(&mut app, 150, 100);
    release(&mut app, 200, 100);
    assert_ne!(app.image.pixel(150, 100), image::WHITE, "nothing was drawn");
    assert_ne!(
        app.image.pixel(199, 100),
        image::WHITE,
        "the end is missing"
    );
    assert!(app.has_unsaved_work() && app.can_undo());
    assert_eq!(app.window_title(), "\u{2022} Untitled \u{2014} Paint");
    app.run(Command::Undo);
    assert_eq!(app.image, before, "one undo takes back one whole stroke");
    assert!(app.can_redo());
    app.run(Command::Redo);
    assert_ne!(app.image.pixel(150, 100), image::WHITE);
}

fn asked(app: &App) -> Option<(String, Vec<String>)> {
    app.document.question().map(|(title, answers)| {
        (
            title.to_owned(),
            answers.into_iter().map(str::to_owned).collect(),
        )
    })
}

#[test]
fn closing_a_changed_picture_asks_whether_to_save_it_first() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let changed = app.image.clone();

    app.request_close();
    let (title, answers) = asked(&app).expect("Save changes?");
    assert_eq!(title, "Save changes to \u{201c}Untitled\u{201d}?");
    assert_eq!(answers, ["Don't save", "Cancel", "Save"]);
    assert!(!app.effects.contains(&Effect::Exit));
    assert_eq!(app.image, changed, "the close request changed the picture");

    app.key(&named(Key::Escape));
    assert!(asked(&app).is_none());
    assert!(!app.effects.contains(&Effect::Exit));
    assert_eq!(app.image, changed, "keeping the picture lost the edit");

    app.request_close();
    let step = app.document.answer(document::Unsaved::Discard);
    app.carry_out(step);
    assert!(app.effects.contains(&Effect::Exit));
}

#[test]
fn saving_on_the_way_out_writes_the_picture_before_the_window_closes() {
    let scratch = Directory::new("paint");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    app.document.opened(&path);
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    app.request_close();
    app.key(&named(Key::Enter));
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert!(formats::decode(&std::fs::read(&path).expect("written")).is_ok());
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn a_clean_picture_closes_without_a_question() {
    let mut app = app();
    app.request_close();
    assert!(asked(&app).is_none());
    assert_eq!(app.effects, [Effect::Exit]);
}

pub(super) fn start_draft(app: &mut App, tool: Tool, marked: bool) {
    app.choose_tool(tool);
    app.settings.colour = RED;
    click(app, 100, 100);
    if marked {
        match tool {
            Tool::Polygon => click(app, 200, 200),
            Tool::Text => Keyboard::new(app).type_in(app, "Keep these words"),
            _ => unreachable!(),
        }
    }
    if tool == Tool::Polygon {
        // The pointer's prospective corner must not become a saved mark.
        moved(app, 300, 100);
    }
    assert!(!app.document.unsaved());
    assert!(!app.can_undo());
}

#[test]
fn closing_finishes_a_polygon_or_text_and_cancel_keeps_one_undoable_mark() {
    for tool in [Tool::Polygon, Tool::Text] {
        let mut app = app();
        let before = app.image.clone();
        start_draft(&mut app, tool, true);
        app.request_close();
        assert!(asked(&app).is_some(), "{tool:?}");
        assert!(!app.effects.contains(&Effect::Exit));
        assert!(app.polygon.is_none() && app.lettering.is_none());
        let finished = app.image.clone();
        assert_ne!(finished, before);
        if tool == Tool::Polygon {
            assert_eq!(app.image.pixel(250, 150), image::WHITE);
            assert_eq!(app.image.pixel(150, 150), RED);
        }
        app.key(&named(Key::Escape));
        assert!(asked(&app).is_none());
        assert_eq!(app.image, finished);
        app.run(Command::Undo);
        assert_eq!(app.image, before);
        assert!(!app.can_undo(), "the draft was one history step");
    }
}

#[test]
fn a_single_corner_or_empty_text_closes_without_a_question_or_history_step() {
    for tool in [Tool::Polygon, Tool::Text] {
        let mut app = app();
        let before = app.image.clone();
        start_draft(&mut app, tool, false);
        app.request_close();
        assert!(asked(&app).is_none(), "{tool:?}");
        assert_eq!(app.effects, [Effect::Exit]);
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
        assert!(app.polygon.is_none() && app.lettering.is_none());
    }
}

#[test]
fn opening_with_a_draft_keeps_the_new_pixels_through_pointer_motion_and_save() {
    let scratch = Directory::new("paint-draft-open");
    let path = scratch.path.join("other.png");
    let other = Image::new(16, 12, BLUE).expect("another picture");
    for tool in [Tool::Polygon, Tool::Text] {
        for marked in [false, true] {
            seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded"))
                .expect("written");
            let mut app = app();
            start_draft(&mut app, tool, marked);
            app.open_path(&path);
            app.tick(0);
            assert_eq!(asked(&app).is_some(), marked, "{tool:?}");
            assert!(app.polygon.is_none() && app.lettering.is_none());
            if marked {
                let step = app.document.answer(document::Unsaved::Discard);
                app.carry_out(step);
            }
            assert_eq!(app.document.path(), Some(path.as_path()));
            assert_eq!(app.image, other);
            moved(&mut app, 8, 6);
            assert_eq!(app.image, other, "pointer motion restored the old picture");
            app.run(Command::Save);
            assert!(!app.status.is_trouble(), "{}", app.status.text());
            assert_eq!(
                formats::decode(&std::fs::read(&path).expect("saved")).unwrap(),
                other
            );
        }
    }
}

#[test]
fn opening_a_malformed_file_keeps_the_picture_and_a_long_picture_opens() {
    let scratch = Directory::new("paint-file-size");
    let huge = scratch.path.join("broken.png");
    seeddesk_atomic_file::write(&huge, b"not a picture").unwrap();
    let mut app = app();
    let before = app.image.clone();
    app.open_path(&huge);
    app.tick(0);
    assert!(app.status.is_trouble());
    assert_eq!(app.image, before);
    assert_eq!(app.document.path(), None);
    assert!(!app.can_undo() && !app.has_unsaved_work());

    let path = scratch.path.join("picture.png");
    let picture = Image::new(8193, 1, BLUE).expect("a long picture");
    seeddesk_atomic_file::write(&path, formats::encode(&picture).expect("encoded"))
        .expect("written");
    app.open_path(&path);
    app.tick(0);
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert_eq!(app.image, picture);
    assert_eq!(app.document.path(), Some(path.as_path()));
}

#[test]
fn a_floating_paste_is_asked_about_before_the_window_closes() {
    let mut app = app();
    app.document.opened(Path::new("/tmp/somewhere.png"));
    let pasted = Image::new(20, 20, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    assert!(app.floating.is_some());
    app.request_close();
    assert!(asked(&app).is_some());
    assert!(app.floating.is_some(), "the paste is where it was");
}

#[test]
fn starting_over_does_not_replace_a_changed_picture_without_confirmation() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let changed = app.image.clone();

    app.run(Command::New);
    assert!(asked(&app).is_some());
    assert_eq!(app.image, changed);

    app.key(&named(Key::Escape));
    assert_eq!(app.image, changed, "keeping the picture lost the edit");
    app.run(Command::New);
    let step = app.document.answer(document::Unsaved::Discard);
    app.carry_out(step);
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
    assert_eq!(app.image.pixel(30, 30), image::WHITE);
    assert!(!app.has_unsaved_work());
}

#[test]
fn a_nonregular_open_keeps_the_unsaved_picture_and_document_path() {
    let mut app = app();
    app.image
        .fill(Rect::new(0, 0, 1, 1), RED, image::Paint::Replace)
        .unwrap();
    app.touched();
    let image = app.image.clone();
    let path = app.document.path().map(std::path::Path::to_path_buf);
    assert_eq!(
        app.open_file_now(std::path::Path::new("/dev/zero")),
        document::Step::Nothing
    );
    assert_eq!(app.image, image);
    assert_eq!(app.document.path(), path.as_deref());
    assert!(app.document.unsaved());
}

#[test]
fn opening_another_file_does_not_replace_a_changed_picture_without_confirmation() {
    let scratch = Directory::new("paint");
    let path = scratch.path.join("other.png");
    let other = Image::new(16, 12, BLUE).expect("another picture");
    seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded")).expect("written");

    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let changed = app.image.clone();
    app.open_path(&path);
    app.tick(0);
    assert!(asked(&app).is_some());
    assert_eq!(app.image, changed);

    let step = app.document.answer(document::Unsaved::Discard);
    app.carry_out(step);
    assert_eq!(app.image, other);
    assert_eq!(app.document.path(), Some(path.as_path()));
    assert!(!app.has_unsaved_work());
}

#[test]
fn the_right_button_draws_in_the_second_colour() {
    let mut app = app();
    app.settings.colour = RED;
    app.secondary = BLUE;
    let point = at(&app, 40, 40);
    app.pointer_moved(point.0, point.1);
    app.pointer_pressed(point.0, point.1, true);
    app.pointer_released(point.0, point.1, 0);
    assert_eq!(app.image.pixel(40, 40), BLUE);
}

#[test]
fn a_shape_follows_the_pointer_and_only_the_last_one_is_kept() {
    let mut app = app();
    app.choose_tool(Tool::Rectangle);
    app.settings.colour = RED;
    press(&mut app, 10, 10);
    moved(&mut app, 300, 200);
    assert_ne!(app.image.pixel(300, 100), image::WHITE, "the first shape");
    release(&mut app, 100, 100);
    assert_eq!(
        app.image.pixel(300, 100),
        image::WHITE,
        "the shape it was pulled through is not left behind"
    );
    assert_ne!(app.image.pixel(100, 50), image::WHITE, "and the last is");
}

#[test]
fn choosing_things_beside_the_picture_changes_what_is_drawn() {
    let mut app = app();
    let layout = app.layout();
    let (tool, area) = layout
        .tools
        .iter()
        .find(|(tool, _)| *tool == Tool::Line)
        .expect("the line tool has a button");
    click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
    assert_eq!(app.tool, *tool);

    let (size, area) = layout
        .sizes
        .iter()
        .find(|(size, _)| *size == 16)
        .expect("sixteen is one of the sizes");
    click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
    assert_eq!(app.settings.size, *size);

    let (index, area) = layout.swatches[5];
    click_at(&mut app, (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0));
    assert_eq!(app.settings.colour, PALETTE[index]);

    assert!(layout.filled.is_empty(), "a line has no inside to fill");
    app.choose_tool(Tool::Rectangle);
    let filled = centre_of(app.layout().filled);
    click_at(&mut app, filled);
    assert!(app.settings.filled);
}

#[test]
fn the_two_colours_swap_on_the_w_key() {
    let mut app = app();
    app.settings.colour = RED;
    app.secondary = BLUE;
    app.key(&key('w', false));
    assert_eq!((app.settings.colour, app.secondary), (BLUE, RED));
    app.key(&key('w', false));
    assert_eq!((app.settings.colour, app.secondary), (RED, BLUE));
}

fn centre_of(area: Rect) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

#[test]
fn a_colour_in_use_opens_the_picker_which_picks_any_colour_at_all() {
    let mut app = app();
    app.settings.colour = RED;
    let layout = app.layout();
    click_at(&mut app, centre_of(layout.primary));
    let places = layout
        .picker(Choosing::First)
        .expect("the window holds the picker");
    assert_eq!(
        app.picking().map(|picking| picking.choosing),
        Some(Choosing::First)
    );
    let far = at(&app, 700, 100);
    click_at(&mut app, far);
    assert!(app.picking().is_none(), "a press off the panel closes it");
    app.run(Command::Undo);

    click_at(&mut app, centre_of(layout.primary));
    press_at(
        &mut app,
        (
            f64::from(places.square.centre_x()),
            f64::from(places.square.bottom() - 1),
        ),
    );
    let channels = app.settings.colour.to_be_bytes();
    assert!(
        channels[1..].iter().all(|channel| *channel < 4),
        "{:08x}",
        app.settings.colour
    );
    let past = (
        f64::from(places.square.x) - 40.0,
        f64::from(places.square.y) - 40.0,
    );
    release_at(&mut app, past);
    assert_eq!(app.settings.colour, 0xffff_ffff, "the white corner");
    assert!(app.drag.is_none(), "nothing behind the picker was pressed");
    click_at(
        &mut app,
        (
            f64::from(places.square.right() - 1),
            f64::from(places.square.y),
        ),
    );
    let third = places.strip.y + places.strip.height / 3;
    click_at(
        &mut app,
        (f64::from(places.strip.centre_x()), f64::from(third)),
    );
    let [_, red, green, blue] = app.settings.colour.to_be_bytes();
    assert!(
        green > 240 && red < 20 && blue < 20,
        "{:08x}",
        app.settings.colour
    );
    app.key(&named(Key::Enter));
    assert!(app.picking().is_none());
    assert!(app.settings.colour >> 8 & 0xff > 240);
}

#[test]
fn the_picker_takes_typed_digits_and_escape_puts_the_colour_back() {
    let mut app = app();
    let mut keyboard = Keyboard::new(&mut app);
    app.secondary = BLUE;
    let layout = app.layout();
    click_at(&mut app, centre_of(layout.secondary));
    assert_eq!(
        app.picking().map(|picking| picking.choosing),
        Some(Choosing::Second)
    );
    keyboard.type_in(&mut app, "#3a7");
    assert_eq!(app.secondary, BLUE, "half typed digits change nothing");
    keyboard.type_in(&mut app, "c4z0");
    assert_eq!(app.secondary, 0xff3a_7c40, "and a stray letter is not kept");
    assert_eq!(
        app.picking()
            .map(|picking| picking.digits.text().to_owned()),
        Some("#3a7c40".to_owned())
    );
    keyboard.press(&mut app, ENTER, None, false);
    assert!(app.picking().is_none());
    assert_eq!(app.secondary, 0xff3a_7c40);
    // Escape puts back what was there before the picker opened.
    click_at(&mut app, centre_of(layout.secondary));
    keyboard.type_in(&mut app, "ffffff");
    assert_eq!(app.secondary, 0xffff_ffff);
    keyboard.press(&mut app, 0xff1b, None, false);
    assert!(app.picking().is_none());
    assert_eq!(app.secondary, 0xff3a_7c40);
    click_at(&mut app, centre_of(layout.secondary));
    keyboard.press(&mut app, BACKSPACE, None, false);
    keyboard.press(&mut app, ENTER, None, false);
    assert!(app.picking().is_some());
    assert!(app.status.is_trouble());
    click_at(&mut app, centre_of(layout.secondary));
    assert!(app.picking().is_none());
}

#[test]
fn a_polygon_is_clicked_corner_by_corner_and_closes_on_its_first() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    app.settings.colour = RED;
    app.settings.filled = true;
    click(&mut app, 100, 300);
    click(&mut app, 200, 100);
    assert_eq!(
        app.polygon.as_ref().map(|draft| draft.corners.len()),
        Some(2)
    );
    moved(&mut app, 300, 300);
    assert_eq!(app.image.pixel(200, 250), RED, "the triangle is shown");
    click(&mut app, 300, 300);
    assert!(!app.can_undo(), "nothing is kept until it is closed");
    // A click near the first corner closes it there rather than adding a
    // fourth beside it.
    click(&mut app, 98, 303);
    assert!(app.polygon.is_none());
    assert_eq!(app.image.pixel(200, 250), RED, "filled inside");
    assert_eq!(app.image.pixel(120, 120), image::WHITE, "and nowhere else");
    assert_eq!(
        app.image.pixel(98, 303),
        image::WHITE,
        "nor where it closed"
    );
    assert!(app.has_unsaved_work());
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(200, 250), image::WHITE);
    assert!(!app.can_undo());
}

#[test]
fn a_filled_polygon_is_closed_however_it_is_ended() {
    let corners = [(50, 50), (250, 60), (150, 220)];
    let inside = (150, 100);
    let close: [&dyn Fn(&mut App); 3] = [
        &|app| app.key(&named(Key::Enter)),
        &|app| click(app, 150, 220),
        &|app| {
            let point = at(app, 300, 300);
            app.pointer_pressed(point.0, point.1, true);
            app.pointer_released(point.0, point.1, 0);
        },
    ];
    for close in close {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.filled = true;
        for (x, y) in corners {
            click(&mut app, x, y);
        }
        close(&mut app);
        assert!(app.polygon.is_none());
        assert_eq!(app.image.pixel(inside.0, inside.1), app.settings.colour);
        assert_eq!(app.image.pixel(300, 300), image::WHITE);
    }
}

#[test]
fn an_outline_ended_where_it_stands_is_left_open_unless_closed_on_its_first_corner() {
    let corners = [(50, 50), (250, 50), (250, 250)];
    let closing_side = (150, 150);
    let ends: [&dyn Fn(&mut App); 3] = [
        &|app| app.key(&named(Key::Enter)),
        &|app| click(app, 250, 250),
        &|app| {
            let point = at(app, 400, 400);
            app.pointer_pressed(point.0, point.1, true);
            app.pointer_released(point.0, point.1, 0);
        },
    ];
    for end in ends {
        let mut app = app();
        app.choose_tool(Tool::Polygon);
        app.settings.size = 4;
        for (x, y) in corners {
            click(&mut app, x, y);
        }
        end(&mut app);
        assert!(app.polygon.is_none());
        assert_ne!(app.image.pixel(150, 50), image::WHITE, "the first side");
        assert_ne!(app.image.pixel(250, 150), image::WHITE, "and the second");
        assert_eq!(
            app.image.pixel(closing_side.0, closing_side.1),
            image::WHITE,
            "but no side back to the first"
        );
        assert!(app.status.text().contains("line"), "{}", app.status.text());
    }
    let mut drawing = app();
    drawing.choose_tool(Tool::Polygon);
    drawing.settings.size = 4;
    for (x, y) in corners {
        click(&mut drawing, x, y);
    }
    moved(&mut drawing, 51, 49);
    assert_ne!(
        drawing.image.pixel(closing_side.0, closing_side.1),
        image::WHITE,
        "the closing side is shown"
    );
    moved(&mut drawing, 300, 300);
    assert_eq!(
        drawing.image.pixel(closing_side.0, closing_side.1),
        image::WHITE,
        "and taken away again"
    );
    click(&mut drawing, 51, 49);
    assert!(drawing.polygon.is_none());
    assert_ne!(
        drawing.image.pixel(closing_side.0, closing_side.1),
        image::WHITE
    );
    assert!(
        drawing.status.text().contains("polygon"),
        "{}",
        drawing.status.text()
    );
    let mut curving = app();
    curving.choose_tool(Tool::Curve);
    curving.settings.size = 4;
    for (x, y) in corners {
        click(&mut curving, x, y);
    }
    curving.key(&named(Key::Enter));
    assert!(
        curving.status.text().contains("open curve"),
        "{}",
        curving.status.text()
    );
    assert_ne!(curving.image.pixel(250, 250), image::WHITE);
    assert_eq!(
        curving.image.pixel(closing_side.0, closing_side.1),
        image::WHITE
    );
    curving.run(Command::Undo);
    assert_eq!(curving.image.pixel(250, 250), image::WHITE);
}

#[test]
fn escape_takes_a_polygon_back_and_backspace_its_last_corner() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    app.settings.size = 4;
    click(&mut app, 50, 50);
    click(&mut app, 250, 50);
    click(&mut app, 250, 250);
    app.key(&named(Key::Backspace));
    assert_eq!(
        app.polygon.as_ref().map(|draft| draft.corners.len()),
        Some(2)
    );
    app.key(&named(Key::Escape));
    assert!(app.polygon.is_none());
    assert!(
        (0..app.image.height())
            .all(|y| (0..app.image.width()).all(|x| app.image.pixel(x, y) == image::WHITE)),
        "the picture is as it was"
    );
    // Undo does the same while the corners are being clicked, rather than
    // taking back whatever came before the polygon.
    click(&mut app, 50, 50);
    click(&mut app, 250, 50);
    assert!(app.enabled(Command::Undo));
    app.run(Command::Undo);
    assert!(app.polygon.is_none());
    assert_eq!(app.image.pixel(150, 50), image::WHITE);
    // Choosing another tool finishes a polygon that has corners enough to
    // draw, and an outline stays hollow.
    click(&mut app, 50, 50);
    click(&mut app, 250, 50);
    click(&mut app, 150, 250);
    app.choose_tool(Tool::Brush);
    assert!(app.polygon.is_none());
    assert_ne!(app.image.pixel(150, 50), image::WHITE, "a side is drawn");
    assert_eq!(app.image.pixel(150, 100), image::WHITE, "and it is hollow");
}

#[test]
fn a_gradient_runs_from_the_first_colour_to_the_second_across_one_area() {
    let mut app = app();
    app.image
        .fill(
            Rect::new(400, 0, 4, 600),
            0xff00_0000,
            image::Paint::Replace,
        )
        .unwrap();
    app.settings.colour = RED;
    app.secondary = BLUE;
    app.settings.tolerance = 0;
    app.choose_tool(Tool::Gradient);
    press(&mut app, 0, 300);
    moved(&mut app, 200, 300);
    release(&mut app, 399, 300);
    assert_eq!(
        app.image.pixel(0, 100),
        RED,
        "the first colour where it began"
    );
    assert_eq!(app.image.pixel(399, 500), BLUE, "the second where it ended");
    let [_, red, _, blue] = app.image.pixel(200, 10).to_be_bytes();
    assert!(
        (100..=155).contains(&red) && (100..=155).contains(&blue),
        "half way along is half of each: {:08x}",
        app.image.pixel(200, 10)
    );
    assert_eq!(
        app.image.pixel(200, 10),
        app.image.pixel(200, 590),
        "and the same all the way across"
    );
    assert_eq!(app.image.pixel(402, 300), 0xff00_0000, "the wall is kept");
    assert_eq!(app.image.pixel(500, 300), image::WHITE, "and the far side");
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(0, 100), image::WHITE);
}

#[test]
fn a_curve_is_clicked_like_a_polygon_and_drawn_round_its_points() {
    let mut app = app();
    app.choose_tool(Tool::Curve);
    app.settings.filled = true;
    app.settings.colour = BLUE;
    for (x, y) in [(100, 100), (300, 100), (300, 300), (100, 300)] {
        click(&mut app, x, y);
    }
    app.key(&named(Key::Enter));
    assert!(app.polygon.is_none());
    assert_eq!(app.image.pixel(200, 200), BLUE);
    assert_eq!(app.image.pixel(200, 95), BLUE, "it bulges past the side");
    assert_eq!(app.image.pixel(310, 310), image::WHITE);
    assert!(app.status.text().contains("curve"), "{}", app.status.text());
    // Changing tool in the middle finishes the shape that was being
    // clicked, as the tool it was begun with.
    app.choose_tool(Tool::Curve);
    click(&mut app, 500, 100);
    click(&mut app, 600, 100);
    click(&mut app, 550, 200);
    app.choose_tool(Tool::Polygon);
    assert!(app.polygon.is_none(), "another tool finishes it");
    assert_ne!(app.image.pixel(550, 130), image::WHITE);
}

#[test]
fn a_colour_mixed_or_picked_is_kept_beside_the_palette() {
    let mut app = app();
    let mut keyboard = Keyboard::new(&mut app);
    let layout = app.layout();
    assert!(app.recent.is_empty());
    click_at(&mut app, centre_of(layout.primary));
    keyboard.type_in(&mut app, "#3a7c40");
    keyboard.press(&mut app, ENTER, None, false);
    assert_eq!(app.recent, vec![0xff3a_7c40]);
    app.image
        .fill(Rect::new(0, 0, 20, 20), 0xff12_3456, image::Paint::Replace)
        .unwrap();
    app.image
        .fill(Rect::new(20, 0, 20, 20), RED, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Picker);
    click(&mut app, 5, 5);
    click(&mut app, 25, 5);
    assert_eq!(app.recent, vec![0xff3a_7c40, 0xff12_3456]);
    let (index, area) = layout.recent[0];
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.colour, app.recent[index]);
    let point = centre_of(layout.recent[1].1);
    app.pointer_moved(point.0, point.1);
    app.pointer_pressed(point.0, point.1, true);
    app.pointer_released(point.0, point.1, 0);
    assert_eq!(app.secondary, 0xff12_3456);
    // Recent colours stay in-place without reordering on duplicate adds; once full, new colours
    // evict the oldest entry.
    for value in 0..6_u32 {
        app.keep_recent(0xff00_0100 + value);
    }
    assert_eq!(app.recent[0], 0xff3a_7c40, "the first is where it was");
    app.keep_recent(0xff12_3456);
    assert_eq!(app.recent.len(), RECENT_COLOURS);
    assert_eq!(app.recent[1], 0xff12_3456);
    app.keep_recent(0xff00_0200);
    assert_eq!(app.recent[0], 0xff00_0200, "the oldest place is taken");
    assert_eq!(app.recent[1], 0xff12_3456, "and nothing else moves");
    app.keep_recent(0xff00_0201);
    assert_eq!(app.recent[1], 0xff00_0201);
    assert_eq!(app.recent.len(), RECENT_COLOURS);
    let mut fresh = self::app();
    let before = fresh.settings.colour;
    click_at(&mut fresh, centre_of(layout.recent[3].1));
    assert_eq!(fresh.settings.colour, before);
}

#[test]
fn the_opacity_chosen_beside_the_tools_is_what_every_tool_lays_down() {
    let mut app = app();
    let layout = app.layout();
    let (opacity, area) = *layout
        .opacities
        .iter()
        .find(|(opacity, _)| *opacity == 25)
        .expect("a quarter is offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.opacity, opacity);
    app.settings.colour = BLUE;
    app.choose_tool(Tool::Rectangle);
    app.settings.filled = true;
    press(&mut app, 10, 10);
    release(&mut app, 50, 50);
    let [alpha, red, _, blue] = app.image.pixel(30, 30).to_be_bytes();
    assert_eq!(alpha, 255, "the picture stays solid");
    assert!(
        (180..=200).contains(&red) && blue == 255,
        "a quarter of blue on white"
    );
    app.secondary = RED;
    app.choose_tool(Tool::Gradient);
    press(&mut app, 100, 300);
    release(&mut app, 700, 300);
    let [_, red, green, blue] = app.image.pixel(100, 300).to_be_bytes();
    assert!(
        green > 180 && blue == 255 && red > 180,
        "{red} {green} {blue}"
    );
    app.run(Command::Undo);
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(30, 30), image::WHITE);
}

#[test]
fn a_star_is_dragged_out_with_the_points_chosen_beside_the_tools() {
    let mut app = app();
    assert!(app.layout().star_points.is_empty());
    let star = app
        .layout()
        .area_of(Target::Tool(Tool::Star))
        .expect("a star button");
    click_at(&mut app, centre_of(star));
    assert_eq!(app.tool, Tool::Star);
    let (points, area) = *app
        .layout()
        .star_points
        .iter()
        .find(|(points, _)| *points == 4)
        .expect("a sparkle is offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.star_points, points);
    assert!(
        app.status.text().contains("4 points"),
        "{}",
        app.status.text()
    );
    app.settings.colour = BLUE;
    app.settings.filled = true;
    press(&mut app, 100, 100);
    moved(&mut app, 150, 150);
    release(&mut app, 199, 199);
    assert_eq!(app.image.pixel(150, 150), BLUE);
    for (x, y) in [(150, 104), (195, 150), (150, 195), (104, 150)] {
        assert_eq!(app.image.pixel(x, y), BLUE, "the arm at {x},{y}");
    }
    for (x, y) in [(110, 110), (190, 110), (190, 190), (110, 190)] {
        assert_eq!(app.image.pixel(x, y), image::WHITE, "the corner at {x},{y}");
    }
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(150, 150), image::WHITE);
}

#[test]
fn a_spray_scatters_as_thickly_as_the_amount_chosen_beside_the_tools() {
    let mut app = app();
    assert!(app.layout().spray_amounts.is_empty());
    let spray = app
        .layout()
        .area_of(Target::Tool(Tool::Spray))
        .expect("a spray button");
    click_at(&mut app, centre_of(spray));
    assert_eq!(app.tool, Tool::Spray);
    assert_eq!(
        app.layout().spray_amounts.len(),
        crate::tool::SPRAY_AMOUNTS.len()
    );
    let (amount, area) = *app
        .layout()
        .spray_amounts
        .iter()
        .find(|(amount, _)| spray_amount_name(*amount) == "Few")
        .expect("a few dots are offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.spray_amount, amount);
    assert!(
        app.status.text().contains("few dots"),
        "{}",
        app.status.text()
    );
    let inked = |app: &App| {
        let (width, height) = (app.image.width(), app.image.height());
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|(x, y)| app.image.pixel(*x, *y) != image::WHITE)
            .count()
    };
    app.settings.colour = BLUE;
    app.settings.size = 32;
    press(&mut app, 20, 100);
    moved(&mut app, 100, 100);
    release(&mut app, 180, 100);
    assert!(inked(&app) > 0, "the sweep left nothing");
    app.run(Command::Undo);
    assert_eq!(inked(&app), 0);
}

#[test]
fn the_brush_strokes_with_the_edge_chosen_beside_the_tools() {
    let mut app = app();
    for tool in Tool::ALL {
        app.choose_tool(tool);
        assert_eq!(
            app.layout().edges.is_empty(),
            !tool.reads_edge(),
            "{tool:?}"
        );
    }
    app.choose_tool(Tool::Brush);
    let (edge, area) = *app
        .layout()
        .edges
        .iter()
        .find(|(edge, _)| *edge == Edge::Hazy)
        .expect("a hazy edge is offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.edge, edge);
    assert!(
        app.status.text().contains("hazy edges"),
        "{}",
        app.status.text()
    );
    app.settings.colour = BLUE;
    app.settings.size = 16;
    press(&mut app, 20, 100);
    moved(&mut app, 100, 100);
    release(&mut app, 180, 100);
    assert_eq!(app.image.pixel(100, 100), BLUE);
    let side = app.image.pixel(100, 105);
    assert!(side != BLUE && side != image::WHITE, "{side:08x}");
    assert_eq!(app.image.pixel(100, 110), image::WHITE);
}

#[test]
fn a_box_an_oval_and_a_glow_are_drawn_turned_as_far_as_the_tilt_chosen() {
    let mut app = app();
    for tool in Tool::ALL {
        app.choose_tool(tool);
        assert_eq!(
            app.layout().tilts.is_empty(),
            !tool.reads_tilt(),
            "{tool:?}"
        );
    }
    assert!(Tool::Ellipse.reads_tilt() && Tool::Rectangle.reads_tilt());
    assert!(Tool::Glow.reads_tilt() && !Tool::Star.reads_tilt());
    let oval = app
        .layout()
        .area_of(Target::Tool(Tool::Ellipse))
        .expect("an oval button");
    click_at(&mut app, centre_of(oval));
    let (tilt, area) = *app
        .layout()
        .tilts
        .iter()
        .find(|(tilt, _)| *tilt == 45)
        .expect("a tilt of 45° is offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.tilt, tilt);
    assert!(
        app.status.text().contains("tilted 45°"),
        "{}",
        app.status.text()
    );
    app.settings.colour = BLUE;
    app.settings.filled = true;
    press(&mut app, 50, 94);
    moved(&mut app, 100, 100);
    release(&mut app, 150, 106);
    for (x, y) in [(100, 100), (125, 125), (75, 75)] {
        assert_eq!(app.image.pixel(x, y), BLUE, "the slant at {x},{y}");
    }
    for (x, y) in [(140, 100), (60, 100), (125, 75)] {
        assert_eq!(
            app.image.pixel(x, y),
            image::WHITE,
            "off the slant at {x},{y}"
        );
    }
    let (_, upright) = *app
        .layout()
        .tilts
        .iter()
        .find(|(tilt, _)| *tilt == 0)
        .expect("upright is offered");
    click_at(&mut app, centre_of(upright));
    assert_eq!(app.settings.tilt, 0);
    assert!(
        app.status.text().contains("upright"),
        "{}",
        app.status.text()
    );
}

#[test]
fn a_line_and_a_curve_are_laid_in_the_dashes_chosen_beside_the_tools() {
    let mut app = app();
    for tool in Tool::ALL {
        app.choose_tool(tool);
        assert_eq!(
            app.layout().dashes.is_empty(),
            !tool.reads_dashes(),
            "{tool:?}"
        );
    }
    let offered = |app: &App, wanted: Dashes| {
        app.layout()
            .dashes
            .iter()
            .find(|(dashes, _)| *dashes == wanted)
            .map(|(_, area)| *area)
            .expect("every way of laying a line is offered")
    };
    let curve = app
        .layout()
        .area_of(Target::Tool(Tool::Curve))
        .expect("a curve button");
    click_at(&mut app, centre_of(curve));
    let button = offered(&app, Dashes::Dotted);
    click_at(&mut app, centre_of(button));
    assert_eq!(app.settings.dashes, Dashes::Dotted);
    assert!(
        app.status.text().contains("dotted lines"),
        "{}",
        app.status.text()
    );
    // Dotted curve places dots at endpoints and every 2x stroke width with bare gaps between.
    app.settings.colour = BLUE;
    app.settings.size = 4;
    for (x, y) in [(100, 100), (200, 100), (300, 100)] {
        click(&mut app, x, y);
    }
    app.key(&named(Key::Enter));
    for x in [100, 108, 196, 292, 300] {
        assert_eq!(app.image.pixel(x, 100), BLUE, "a dot at {x}");
    }
    for x in [104, 200, 296] {
        assert_eq!(app.image.pixel(x, 100), image::WHITE, "a gap at {x}");
    }
    let line = app
        .layout()
        .area_of(Target::Tool(Tool::Line))
        .expect("a line button");
    click_at(&mut app, centre_of(line));
    let button = offered(&app, Dashes::Dashed);
    click_at(&mut app, centre_of(button));
    press(&mut app, 100, 200);
    moved(&mut app, 200, 200);
    release(&mut app, 300, 200);
    let bare = (100..=300)
        .filter(|x| app.image.pixel(*x, 200) == image::WHITE)
        .count();
    assert!((40..=120).contains(&bare), "{bare} bare pixels along it");
    let button = offered(&app, Dashes::Solid);
    click_at(&mut app, centre_of(button));
    assert!(
        app.status.text().contains("solid lines"),
        "{}",
        app.status.text()
    );
    press(&mut app, 100, 300);
    moved(&mut app, 200, 300);
    release(&mut app, 300, 300);
    assert!((100..=300).all(|x| app.image.pixel(x, 300) == BLUE));
}

#[test]
fn a_line_fades_out_with_the_edge_chosen_under_its_dashes() {
    let mut app = app();
    let line = app
        .layout()
        .area_of(Target::Tool(Tool::Line))
        .expect("a line button");
    click_at(&mut app, centre_of(line));
    // The line's edges stand under its ways of laying a line, never on
    // top of them.
    let layout = app.layout();
    let lowest_dash = layout
        .dashes
        .iter()
        .map(|(_, area)| area.bottom())
        .max()
        .expect("dashes are offered for the line");
    assert_eq!(layout.edges.len(), Edge::ALL.len());
    assert!(layout.edges.iter().all(|(_, area)| area.y >= lowest_dash));
    let fading = layout
        .dashes
        .iter()
        .find(|(dashes, _)| *dashes == Dashes::Fading)
        .map(|(_, area)| *area)
        .expect("fading lines are offered");
    let hazy = layout
        .edges
        .iter()
        .find(|(edge, _)| *edge == Edge::Hazy)
        .map(|(_, area)| *area)
        .expect("a hazy edge is offered for the line");
    click_at(&mut app, centre_of(fading));
    assert_eq!(app.settings.dashes, Dashes::Fading);
    assert!(
        app.status.text().contains("fading lines"),
        "{}",
        app.status.text()
    );
    click_at(&mut app, centre_of(hazy));
    assert_eq!(app.settings.edge, Edge::Hazy);
    assert!(
        app.status.text().contains("lines with hazy edges"),
        "{}",
        app.status.text()
    );
    app.settings.colour = BLUE;
    app.settings.size = 16;
    press(&mut app, 100, 300);
    moved(&mut app, 100, 200);
    release(&mut app, 100, 100);
    let blue = |pixel: u32| 255 - ((pixel >> 16) & 0xff);
    assert!(blue(app.image.pixel(100, 298)) >= 240);
    let halfway = blue(app.image.pixel(100, 200));
    assert!((100..=155).contains(&halfway), "{halfway}");
    assert!(blue(app.image.pixel(100, 102)) <= 10);
    assert!(blue(app.image.pixel(104, 200)) < halfway);
    assert_eq!(app.image.pixel(109, 200), image::WHITE);
}

#[test]
fn words_typed_with_the_text_tool_stand_where_it_was_clicked_until_enter_puts_them_down() {
    let mut app = app();
    for tool in Tool::ALL {
        app.choose_tool(tool);
        assert_eq!(
            app.layout().text_sizes.is_empty(),
            !tool.reads_text_size(),
            "{tool:?}"
        );
    }
    let text_tool = app
        .layout()
        .area_of(Target::Tool(Tool::Text))
        .expect("a text button");
    click_at(&mut app, centre_of(text_tool));
    assert_eq!(app.tool, Tool::Text);
    let (size, area) = *app
        .layout()
        .text_sizes
        .iter()
        .find(|(size, _)| *size == 48)
        .expect("letters 48 pixels tall are offered");
    click_at(&mut app, centre_of(area));
    assert_eq!(app.settings.text_size, size);
    assert!(app.status.text().contains("48"), "{}", app.status.text());
    app.settings.colour = BLUE;
    let mut keyboard = Keyboard::new(&mut app);
    let before = app.image.clone();
    click(&mut app, 100, 200);
    assert!(app.lettering.is_some());
    // The keys are the shared field's, typing rather than choosing tools:
    // an i is the picker's letter.
    keyboard.type_in(&mut app, "Hi");
    assert_eq!(app.tool, Tool::Text);
    let blue: Vec<(i32, i32)> = (0..app.image.height())
        .flat_map(|y| (0..app.image.width()).map(move |x| (x, y)))
        .filter(|(x, y)| app.image.pixel(*x, *y) == BLUE)
        .collect();
    let left = blue.iter().map(|point| point.0).min().expect("letters");
    let top = blue.iter().map(|point| point.1).min().expect("letters");
    let bottom = blue.iter().map(|point| point.1).max().expect("letters");
    // They begin at the click, half way up their capitals.
    assert!((100..110).contains(&left), "{left}");
    assert!(top < 200 && bottom > 200, "{top}..{bottom}");
    assert!(bottom - top > 30, "letters 48 pixels tall: {top}..{bottom}");
    let view = app.lettering_view().expect("the words have the keys");
    let (start, _) = app.placement().window_point(100.0, 200.0);
    assert_eq!(view.area.x, start.round() as i32);
    assert!(view.area.y < at(&app, 100, top).1 as i32);
    keyboard.press(&mut app, BACKSPACE, None, false);
    assert_eq!(
        app.lettering.as_ref().map(|words| words.field.text()),
        Some("H")
    );
    keyboard.type_in(&mut app, "i!");
    keyboard.press(&mut app, ENTER, None, false);
    assert!(app.lettering.is_none());
    assert!(app.status.text().contains("Hi!"), "{}", app.status.text());
    let lettered = app.image.clone();
    assert!(lettered != before);
    app.run(Command::Undo);
    assert!(app.image == before);
    app.run(Command::Redo);
    assert!(app.image == lettered);
    click(&mut app, 300, 300);
    keyboard.type_in(&mut app, "gone");
    assert!(app.image != lettered);
    keyboard.press(&mut app, ESCAPE, None, false);
    assert!(app.lettering.is_none());
    assert!(app.image == lettered);
    click(&mut app, 300, 300);
    app.choose_tool(Tool::Brush);
    assert!(app.lettering.is_none());
    assert!(app.image == lettered);
    app.choose_tool(Tool::Text);
    click(&mut app, 300, 300);
    keyboard.type_in(&mut app, "red");
    let swatch = app
        .layout()
        .swatches
        .iter()
        .find(|(index, _)| PALETTE[*index] == RED)
        .map(|(_, area)| *area)
        .expect("red is in the palette");
    click_at(&mut app, centre_of(swatch));
    assert!(
        app.lettering.is_some(),
        "a colour does not put the words down"
    );
    app.choose_tool(Tool::Brush);
    assert!(app.lettering.is_none());
    let red = (280..400)
        .flat_map(|x| (260..330).map(move |y| (x, y)))
        .filter(|(x, y)| app.image.pixel(*x, *y) == RED)
        .count();
    assert!(red > 20, "{red}");
}

#[test]
fn the_undo_button_takes_back_a_first_text_draft_and_keeps_what_came_before() {
    for typed in ["", "Hi"] {
        for earlier in [false, true] {
            let mut app = app();
            if earlier {
                app.settings.colour = RED;
                click(&mut app, 10, 10);
            }
            let base = app.image.clone();
            let undoable = app.can_undo();
            app.choose_tool(Tool::Text);
            let mut keyboard = Keyboard::new(&mut app);
            click(&mut app, 100, 200);
            keyboard.type_in(&mut app, typed);
            assert!(app.lettering.is_some());
            app.run(Command::ZoomIn);
            assert!(app.lettering.is_some());
            // The toolbar and the palette read the same table.
            let undo = Command::Undo as u32;
            assert!(
                app.window_commands().get(undo).is_some_and(|c| c.enabled),
                "{typed:?} {earlier}"
            );
            assert!(app.run_window_command(undo));
            assert!(app.lettering.is_none());
            assert!(app.image == base, "{typed:?} {earlier}");
            assert_eq!(app.can_undo(), undoable, "no step was invented");
            assert!(!app.can_redo());
            if earlier {
                assert!(app.run_window_command(undo));
                assert_eq!(app.image.pixel(10, 10), image::WHITE);
            } else {
                assert!(!app.enabled(Command::Undo));
            }
        }
    }
}

#[test]
fn a_tiny_polygon_takes_a_click_near_its_first_corner_as_another_corner() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    app.settings.filled = true;
    let corners = [
        (100, 91),
        (102, 98),
        (109, 100),
        (102, 102),
        (100, 109),
        (98, 102),
        (91, 100),
        (98, 98),
    ];
    for (x, y) in corners {
        click(&mut app, x, y);
    }
    assert_eq!(
        app.polygon.as_ref().map(|draft| draft.corners.len()),
        Some(corners.len()),
        "every corner was taken"
    );
    app.key(&named(Key::Enter));
    assert!(app.polygon.is_none());
}

#[test]
fn a_polygon_may_reach_past_the_edge_of_the_picture() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    app.settings.filled = true;
    app.settings.colour = BLUE;
    click(&mut app, 10, 10);
    // Off the picture, in the room round it: a corner, not a push.
    let outside = at(&app, -30, 300);
    click_at(&mut app, outside);
    click(&mut app, 200, 300);
    app.key(&named(Key::Enter));
    assert_eq!(app.image.pixel(1, 200), BLUE);
    assert!(app.drag.is_none());
}

#[test]
fn a_selection_is_dragged_out_and_the_picture_is_cropped_to_it() {
    let mut app = app();
    app.choose_tool(Tool::Select);
    press(&mut app, 100, 50);
    release(&mut app, 299, 249);
    assert_eq!(app.selection, Some(Rect::new(100, 50, 200, 200)));
    // Deselect first: a drag begun inside an existing selection moves it instead of starting a
    // reverse selection.
    app.run(Command::Deselect);
    press(&mut app, 299, 249);
    release(&mut app, 100, 50);
    assert_eq!(app.selection, Some(Rect::new(100, 50, 200, 200)));
    app.run(Command::Crop);
    assert_eq!((app.image.width(), app.image.height()), (200, 200));
    assert_eq!(
        app.selection, None,
        "what was cropped to is no longer a part"
    );
    assert!(app.can_undo());
    app.run(Command::Undo);
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT),
        "and undoing a crop brings the whole picture back"
    );
}

#[test]
fn escape_drops_the_selection() {
    let mut app = app();
    app.selection = Some(Rect::new(0, 0, 40, 30));
    app.key(&named(Key::Escape));
    assert_eq!(app.selection, None);
}

#[test]
fn clearing_a_selection_takes_the_second_colour() {
    let mut app = app();
    app.secondary = BLUE;
    app.selection = Some(Rect::new(10, 10, 20, 20));
    app.run(Command::Delete);
    assert_eq!(app.image.pixel(15, 15), BLUE);
    assert_eq!(app.image.pixel(40, 40), image::WHITE);
    assert!(app.can_undo());
}

#[test]
fn pixelating_a_selection_hides_it_under_blocks_and_undo_brings_it_back() {
    let mut app = app();
    assert!(
        !app.enabled(Command::Pixelate),
        "there is nothing chosen to pixelate"
    );
    for x in (20..80).step_by(3) {
        app.image
            .fill(Rect::new(x, 30, 1, 10), 0xff00_0000, image::Paint::Replace)
            .unwrap();
    }
    let before = app.image.clone();
    let selection = Rect::new(20, 30, 60, 12);
    app.selection = Some(selection);
    assert_eq!(pixelation_block(selection), PIXELATION_LEAST);
    app.run(Command::Pixelate);
    assert_ne!(app.image, before);
    for left in (20..80).step_by(PIXELATION_LEAST as usize) {
        let colour = app.image.pixel(left, 30);
        for y in 30..42 {
            for x in left..(left + PIXELATION_LEAST).min(80) {
                assert_eq!(app.image.pixel(x, y), colour, "({x}, {y})");
            }
        }
    }
    assert_eq!(app.image.pixel(19, 35), before.pixel(19, 35));
    assert_eq!(app.image.pixel(20, 45), before.pixel(20, 45));
    app.run(Command::Undo);
    assert_eq!(app.image, before, "one undo takes the whole of it back");
}

#[test]
fn pixelation_blocks_grow_with_the_selection_within_their_bounds() {
    assert_eq!(pixelation_block(Rect::new(0, 0, 30, 12)), PIXELATION_LEAST);
    assert_eq!(pixelation_block(Rect::new(0, 0, 120, 90)), 30);
    assert_eq!(pixelation_block(Rect::new(0, 0, 900, 600)), PIXELATION_MOST);
}

#[test]
fn resizing_the_picture_keeps_what_is_on_it() {
    let mut app = app();
    app.image
        .fill(
            Rect::new(0, 0, DEFAULT_WIDTH / 2, DEFAULT_HEIGHT),
            RED,
            image::Paint::Replace,
        )
        .unwrap();
    app.resize_to(400, 300);
    assert_eq!((app.image.width(), app.image.height()), (400, 300));
    assert_eq!(app.image.pixel(50, 50), RED, "the red half is still red");
    assert_eq!(app.image.pixel(350, 50), image::WHITE);
    app.run(Command::Undo);
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
}

#[test]
fn the_resize_panel_keeps_the_proportions_while_it_is_typed_into() {
    let mut app = app();
    app.run(Command::Resize);
    let mut keyboard = Keyboard::new(&mut app);
    let dialog = app.dialog.as_ref().expect("the panel opened");
    assert_eq!(dialog.fields[0].text(), DEFAULT_WIDTH.to_string());
    assert!(dialog.keep);
    keyboard.press(&mut app, BACKSPACE, None, true);
    keyboard.type_in(&mut app, "400");
    let dialog = app.dialog.as_ref().expect("still open");
    assert_eq!(dialog.fields[0].text(), "400");
    assert_eq!(dialog.fields[1].text(), "300", "the height followed it");
    keyboard.press(&mut app, ENTER, Some("\r"), false);
    assert!(app.dialog.is_none());
    assert_eq!((app.image.width(), app.image.height()), (400, 300));
}

#[test]
fn a_size_keeps_numeric_grammar_and_filters_unit_letters() {
    let mut app = app();
    app.run(Command::Resize);
    let mut keyboard = Keyboard::new(&mut app);
    keyboard.press(&mut app, TAB, Some("\t"), false);
    assert_eq!(
        app.dialog.as_ref().map(|dialog| dialog.focus),
        Some(1),
        "Tab moved to the height, which is all selected"
    );
    keyboard.type_in(&mut app, "3x0");
    let dialog = app.dialog.as_ref().expect("still open");
    assert_eq!(
        dialog.fields[1].text(),
        "30",
        "a letter is not part of a size"
    );
    assert_eq!(dialog.fields[0].text(), "40", "and the width followed");
    // A paste reaches a field through the same door typing does, and the
    // shared number field keeps only what a size can hold of it.
    let mut host = FieldHost {
        app: &mut app,
        text: &keyboard.text,
    };
    assert!(host.insert_field_text("0px"), "the digit in it is kept");
    assert!(!host.insert_field_text("px"), "nothing in it was a size");
    let height = &app.dialog.as_ref().expect("still open").fields[1];
    assert_eq!(height.text(), "300");
    assert_eq!(height.typed(), Some(300.0));
}

#[test]
fn pasted_sizes_keep_signs_and_decimal_marks_and_explain_settlement() {
    for (input, expected, adjusted) in [
        ("-640", 1, true),
        ("1024.0", 1024, false),
        ("1,024", 1, true),
    ] {
        let mut app = app();
        app.run(Command::Resize);
        app.dialog.as_mut().unwrap().keep = false;
        let mut keyboard = Keyboard::new(&mut app);
        keyboard.press(&mut app, BACKSPACE, None, true);
        let mut host = FieldHost {
            app: &mut app,
            text: &keyboard.text,
        };
        assert!(host.insert_field_text(input));
        host.text_field_changed();
        let number = &app.dialog.as_ref().unwrap().fields[0];
        assert_eq!(number.text(), input);
        assert_eq!(number.typed(), Some(f64::from(expected)));
        assert_eq!(number.adjustment_note().is_some(), adjusted);
        let tip = crate::view::number_adjustment_tip(&app, &app.layout(), &keyboard.text);
        assert_eq!(tip.is_some(), adjusted);
        keyboard.press(&mut app, ENTER, None, false);
        assert_eq!(app.image.width(), expected);
    }
}

#[test]
fn a_size_steps_with_the_keys_the_wheel_and_its_arrows_and_stays_a_size() {
    const UP: u32 = 0xff52;
    const PAGE_DOWN: u32 = 0xff56;
    let mut app = app();
    app.run(Command::Resize);
    let mut keyboard = Keyboard::new(&mut app);
    let sizes = |app: &App| {
        let dialog = app.dialog.as_ref().expect("the panel is up");
        (
            dialog.fields[0].text().to_owned(),
            dialog.fields[1].text().to_owned(),
        )
    };
    let shown = |width: &str, height: &str| (width.to_owned(), height.to_owned());
    keyboard.press(&mut app, UP, None, false);
    assert_eq!(sizes(&app), shown("801", "601"), "the height followed");
    keyboard.press(&mut app, PAGE_DOWN, None, false);
    assert_eq!(sizes(&app), shown("791", "593"));

    let height = app.size_places(1).expect("the height is laid out");
    app.pointer_event(
        (
            f64::from(height.content.centre_x()),
            f64::from(height.content.centre_y()),
        ),
        &wheel(0, -1),
        no_modifiers(),
    );
    assert_eq!(sizes(&app), shown("792", "594"));
    assert_eq!(app.dialog.as_ref().map(|dialog| dialog.focus), Some(0));

    let width = app.size_places(0).expect("the width is laid out");
    let arrow = (
        f64::from(width.down.centre_x()),
        f64::from(width.down.centre_y()),
    );
    click_at(&mut app, arrow);
    assert_eq!(sizes(&app), shown("791", "593"));

    if let Some(dialog) = &mut app.dialog {
        dialog.keep = false;
    }
    keyboard.press(&mut app, 0x61, None, true);
    keyboard.type_in(&mut app, &(i64::from(image::MAX_DIMENSION) + 1).to_string());
    keyboard.press(&mut app, TAB, Some("\t"), false);
    assert_eq!(sizes(&app).0, image::MAX_DIMENSION.to_string());
    // Tab goes on through the panel's other controls and comes back round to the width.
    for _ in 1..app.dialog.as_ref().unwrap().stops().len() {
        keyboard.press(&mut app, TAB, Some("\t"), false);
    }
    keyboard.press(&mut app, UP, None, false);
    assert_eq!(sizes(&app).0, image::MAX_DIMENSION.to_string());
    keyboard.press(&mut app, 0x61, None, true);
    keyboard.type_in(&mut app, "0");
    keyboard.press(&mut app, PAGE_DOWN, None, false);
    assert_eq!(sizes(&app), shown("1", "593"));
    keyboard.press(&mut app, ENTER, Some("\r"), false);
    assert!(app.dialog.is_none());
    assert_eq!((app.image.width(), app.image.height()), (1, 593));
}

#[test]
fn the_resize_panel_refuses_a_size_that_is_not_one() {
    let mut app = app();
    app.run(Command::Resize);
    if let Some(dialog) = &mut app.dialog {
        dialog.keep = false;
        dialog.fields[0].field_mut().set("nought");
    }
    app.key(&named(Key::Enter));
    let dialog = app
        .dialog
        .as_ref()
        .expect("the panel stays open to be fixed");
    assert!(
        dialog.fields[0].is_wrong(),
        "and what is typed is still there"
    );
    assert!(app.status.is_trouble());
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
    app.key(&named(Key::Escape));
    let dialog = app.dialog.as_ref().expect("the size was given back");
    assert_eq!(dialog.fields[0].text(), DEFAULT_WIDTH.to_string());
    app.key(&named(Key::Escape));
    assert!(app.dialog.is_none());
}

#[test]
fn a_percentage_button_fills_the_panel_in() {
    let mut app = app();
    app.run(Command::Resize);
    app.activate(Target::Scale(50));
    let dialog = app.dialog.as_ref().expect("still open");
    assert_eq!(dialog.fields[0].text(), (DEFAULT_WIDTH / 2).to_string());
    assert_eq!(dialog.fields[1].text(), (DEFAULT_HEIGHT / 2).to_string());
    assert_eq!(dialog.fields[0].value(), f64::from(DEFAULT_WIDTH / 2));
    assert_eq!(dialog.fields[1].value(), f64::from(DEFAULT_HEIGHT / 2));
}

#[test]
fn a_paste_onto_an_untouched_picture_becomes_the_picture() {
    let mut app = app();
    let pasted = Image::new(320, 240, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    assert_eq!((app.image.width(), app.image.height()), (320, 240));
    assert_eq!(app.image.pixel(1, 1), BLUE);
    assert!(app.floating.is_none(), "there is nothing left floating");
    assert!(
        app.has_unsaved_work(),
        "the pasted picture has not been saved"
    );
    assert!(!app.status.is_trouble());
}

#[test]
fn a_paste_onto_a_drawn_picture_floats_until_it_is_put_down() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 10, 10);
    assert!(app.has_unsaved_work());
    let pasted = Image::new(100, 80, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    let floating = app.floating.as_ref().expect("it floats");
    assert_eq!((floating.image.width(), floating.image.height()), (100, 80));
    assert_eq!(
        app.image.pixel(floating.x + 5, floating.y + 5),
        image::WHITE,
        "and has not landed on the picture yet"
    );
    let grab = (floating.x + 2, floating.y + 2);
    press(&mut app, grab.0, grab.1);
    release(&mut app, 200, 200);
    let floating = app.floating.as_ref().expect("still floating");
    assert_eq!((floating.x, floating.y), (198, 198));
    app.key(&named(Key::Enter));
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(200, 200), BLUE);
    assert_eq!(app.selection, Some(Rect::new(198, 198, 100, 80)));
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(200, 200), image::WHITE);
}

#[test]
fn a_paste_onto_a_picture_that_came_from_a_file_keeps_the_file_open() {
    // Replacing the whole picture is only right for the empty sheet a
    // window starts on. A picture somebody opened is one they are working
    // on, even before they have changed anything.
    let mut app = app();
    app.document.opened(Path::new("/tmp/somewhere.png"));
    assert!(!app.has_unsaved_work());
    let pasted = Image::new(60, 60, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    assert!(app.floating.is_some(), "it floated instead of replacing");
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
}

#[test]
fn the_right_button_on_a_colour_sets_the_second_one() {
    let mut app = app();
    let (index, area) = app.layout().swatches[16];
    let point = (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0);
    app.pointer_moved(point.0, point.1);
    app.pointer_pressed(point.0, point.1, true);
    app.pointer_released(point.0, point.1, 0);
    assert_eq!(app.secondary, PALETTE[index]);
    assert_ne!(
        app.settings.colour, PALETTE[index],
        "the first is untouched"
    );
    click_at(&mut app, point);
    assert_eq!(app.settings.colour, PALETTE[index]);
}

#[test]
fn saving_asks_file_explorer_which_file() {
    let (asked, _explorer) = file_explorer();
    let mut app = app();
    app.run(Command::Save);
    let question = asked
        .borrow()
        .last()
        .cloned()
        .expect("File Explorer was asked");
    assert_eq!(
        question.purpose(),
        seeddesk_app_services::file_chooser::Purpose::Save
    );
    assert_eq!(
        question.filters()[0].extensions(),
        ["png"],
        "File Explorer ends the name the one way Paint can write"
    );
    assert!(app.dialog.is_none(), "the old typed-path panel is gone");
}

#[test]
fn opening_a_picture_retires_a_stale_shape_drag() {
    let scratch = Directory::new("paint");
    let path = scratch.path.join("next.png");
    let picture = Image::new(30, 20, BLUE).expect("a picture");
    seeddesk_atomic_file::write(&path, formats::encode(&picture).expect("PNG")).expect("file");
    let mut app = app();
    app.choose_tool(Tool::Rectangle);
    press(&mut app, 100, 100);
    moved(&mut app, 140, 120);
    assert!(app.drag.is_some());
    app.open_file_now(&path);
    app.tick(0);
    assert!(app.drag.is_none());
    moved(&mut app, 160, 140);
    assert_eq!(app.image, picture);
}

#[test]
fn a_pointer_that_leaves_in_the_middle_of_a_stroke_finishes_it() {
    let mut app = app();
    app.settings.colour = RED;
    press(&mut app, 100, 100);
    moved(&mut app, 140, 100);
    app.pointer_left();
    assert!(app.drag.is_none(), "the stroke is still being drawn");
    assert!(app.can_undo(), "and it cannot be taken back");
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(120, 100), image::WHITE);
}

#[test]
fn a_paste_larger_than_the_picture_grows_it_rather_than_cutting_it_off() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 10, 10);
    let pasted = Image::new(1200, 900, BLUE).expect("a large picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    assert_eq!((app.image.width(), app.image.height()), (1200, 900));
    let floating = app.floating.as_ref().expect("it floats");
    assert_eq!((floating.x, floating.y), (0, 0));
    app.settle_floating().expect("it lands");
    assert_eq!(app.image.pixel(1100, 800), BLUE);
}

#[test]
fn undo_takes_back_a_paste_before_it_takes_back_anything_else() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 10, 10);
    let pasted = Image::new(40, 40, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    assert!(app.floating.is_some());
    app.run(Command::Undo);
    assert!(app.floating.is_none(), "the paste went first");
    assert_ne!(
        app.image.pixel(10, 10),
        image::WHITE,
        "and the stroke stayed"
    );
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(10, 10), image::WHITE);
}

#[test]
fn redo_brings_back_a_paste_undo_took_before_it_landed() {
    let scratch = Directory::new("paint-paste-redo");
    for earlier in [false, true] {
        let mut app = app();
        if earlier {
            app.settings.colour = RED;
            click(&mut app, 10, 10);
        } else {
            app.document.opened(&scratch.path.join("kept.png"));
        }
        let steps = app.history.undo_steps();
        let base = app.image.clone();
        let pasted = Image::new(40, 30, BLUE).expect("a picture");
        let bytes = formats::encode(&pasted).expect("it encodes");
        app.pasted_image(&bytes);
        let floating = app.floating.as_mut().expect("the paste floats");
        (floating.x, floating.y) = (25, 35);
        app.run(Command::Undo);
        assert!(app.floating.is_none());
        assert!(app.image == base, "{earlier}");
        assert_eq!(app.history.undo_steps(), steps, "older steps stay");
        assert!(app.enabled(Command::Redo));
        app.run(Command::Redo);
        let floating = app.floating.as_ref().expect("the paste is back");
        assert!(floating.image == pasted);
        assert_eq!((floating.x, floating.y), (25, 35));
        assert!(floating.lifted.is_none());
        assert!(app.image == base, "it is still not put down");
        app.run(Command::Undo);
        assert!(app.floating.is_none() && app.image == base);
        app.run(Command::Redo);
        assert!(app.floating.is_some());
        app.run_window_command(WindowCommand::Accept.id());
        assert!(app.floating.is_none());
        assert_eq!(app.image.pixel(30, 40), BLUE);
        assert_eq!(app.history.undo_steps(), steps + 1);
        app.run(Command::Undo);
        assert!(app.image == base && app.floating.is_none());
        app.run(Command::Redo);
        assert_eq!(app.image.pixel(30, 40), BLUE);
        app.pasted_image(&bytes);
        app.run(Command::Undo);
        assert!(app.can_redo());
        app.choose_tool(Tool::Brush);
        app.settings.colour = RED;
        click(&mut app, 300, 300);
        assert!(!app.can_redo());
        // Escape gives a paste up without leaving anything to redo or
        // a step that changes nothing.
        let steps = app.history.undo_steps();
        app.pasted_image(&bytes);
        app.key(&named(Key::Escape));
        assert!(app.floating.is_none());
        assert!(!app.can_redo());
        assert_eq!(app.history.undo_steps(), steps);
    }
}

fn offers(app: &App) -> usize {
    app.effects
        .iter()
        .filter(|effect| matches!(effect, Effect::OfferClipboard(..)))
        .count()
}

#[test]
fn copies_are_encoded_away_from_the_window_and_only_the_latest_is_offered() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 20, 20);
    let held = hold_work(&mut app.copy_work);
    let before = app.image.clone();
    app.selection = Some(Rect::new(10, 10, 30, 30));
    app.run(Command::Cut);
    assert_eq!(offers(&app), 0);
    assert!(app.image == before, "nothing is cut before it is offered");
    assert!(app.picture_io_pending());
    // Newer requests replace the one still waiting, never the one being
    // encoded, and only the last one asked for is offered.
    app.selection = Some(Rect::new(0, 0, 4, 3));
    app.run(Command::Copy);
    app.run(Command::Copy);
    assert_eq!(held.borrow().len(), 1);
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_copy(job)).unwrap();
    app.tick(0);
    assert_eq!(offers(&app), 0, "the cut was superseded");
    let (job, send) = held.borrow_mut().remove(0);
    assert_eq!(job.id, app.copy_id);
    send.send(work_copy(job)).unwrap();
    app.tick(0);
    assert_eq!(offers(&app), 1);
    assert_eq!(
        offered(&app),
        before.cropped(Rect::new(0, 0, 4, 3)).unwrap()
    );
    app.clipboard_offered(app.copy_id, true);
    assert!(app.image == before, "copying leaves the picture alone");
    assert!(!app.picture_io_pending());
}

#[test]
fn a_paste_is_decoded_away_from_the_window_and_lands_only_on_its_document() {
    for replaced in [false, true] {
        let mut app = app();
        let held = hold_work(&mut app.paste_work);
        let pasted = Image::new(3, 2, BLUE).unwrap();
        app.pasted_image(&formats::encode(&pasted).unwrap());
        assert!(app.image != pasted);
        assert!(app.picture_io_pending());
        if replaced {
            app.run(Command::New);
        }
        let image = app.image.clone();
        let status = app.status.text().to_owned();
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_paste(job)).unwrap();
        app.tick(0);
        if replaced {
            assert!(app.image == image);
            assert_eq!(app.status.text(), status);
        } else {
            assert!(app.image == pasted);
        }
        assert!(!app.picture_io_pending());
    }
}

#[test]
fn a_recovered_copy_is_read_away_from_the_window_and_waits_for_newer_work() {
    for edited in [false, true] {
        let scratch = Directory::new("paint-withheld-recovery");
        let unsaved = scratch.path.join("unsaved");
        let mut app = app();
        let held = hold_work(&mut app.recovery_work);
        let lost = Image::new(5, 4, RED).unwrap();
        let copy = plain_recovery_copy(lost.clone());
        // Accept an owned crash copy through the document flow, so its
        // recovery completion can adopt the copy and mark it unsaved.
        let mut crashed: Flow<FileChoice> = Flow::keeping(
            document_kind(),
            document::Recent::unkept(),
            document::Autosave::in_directory(Some(unsaved.clone())),
        );
        crashed.changed(Instant::now());
        crashed.keep_copy(copy.encode().unwrap());
        crashed.flush();
        crashed.finish_recovery_for_test();
        drop(crashed);
        app.document.look_in(&unsaved);
        app.document.flush_recovery_scan();
        assert_eq!(asked(&app).unwrap().0, "Recover unsaved work?");
        app.key(&named(Key::Enter));
        assert!(app.image != lost, "nothing is adopted before it is read");
        assert!(!app.document.unsaved(), "the held copy is not adopted");
        if edited {
            app.settings.colour = BLUE;
            click(&mut app, 30, 30);
        }
        let image = app.image.clone();
        let (job, send) = held.borrow_mut().remove(0);
        send.send(work_recovery(job)).unwrap();
        app.tick(0);
        if edited {
            assert!(app.image == image, "newer work is not replaced");
        } else {
            assert!(app.image == lost);
            assert!(app.document.unsaved());
        }
    }
}

#[test]
fn what_the_clipboard_is_offered_is_the_selection_or_the_whole_picture() {
    let mut app = app();
    app.image
        .fill(Rect::new(0, 0, 50, 50), RED, image::Paint::Replace)
        .unwrap();
    app.selection = Some(Rect::new(0, 0, 20, 20));
    app.run(Command::Copy);
    let read = offered(&app);
    assert_eq!((read.width(), read.height()), (20, 20));
    assert_eq!(read.pixel(1, 1), RED);

    app.selection = None;
    app.run(Command::Copy);
    let read = offered(&app);
    assert_eq!(
        (read.width(), read.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
}

#[test]
fn cutting_copies_and_then_clears() {
    let mut app = app();
    app.secondary = BLUE;
    app.image
        .fill(Rect::new(0, 0, 50, 50), RED, image::Paint::Replace)
        .unwrap();
    app.selection = Some(Rect::new(0, 0, 20, 20));
    app.run(Command::Cut);
    let read = offered(&app);
    app.clipboard_offered(app.copy_id, true);
    assert_eq!(read.pixel(1, 1), RED, "what was cut is on the clipboard");
    assert_eq!(app.image.pixel(1, 1), BLUE, "and gone from the picture");
}

#[test]
fn a_clipboard_holding_nothing_useful_says_so_rather_than_failing_quietly() {
    let mut app = app();
    app.pasted_image(b"not a picture at all");
    assert!(app.status.is_trouble());
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
    app.paste_found_nothing();
    assert!(app.status.is_trouble());
}

#[test]
fn a_picture_is_written_to_a_file_and_read_back_from_it() {
    let (asked, _explorer) = file_explorer();
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 30, 30);
    let scratch = Directory::new("paint");
    let directory = &scratch.path;
    let path = directory.join("picture.png");
    app.run(Command::Save);
    assert!(app.choosing(), "Save asks where");
    answer(&mut app, chose(&path));
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert_eq!(app.document.path(), Some(path.as_path()));
    assert!(
        !app.has_unsaved_work(),
        "a successful save is not still unsaved"
    );
    assert_eq!(app.window_title(), "picture.png \u{2014} Paint");
    click(&mut app, 60, 60);
    app.run(Command::Save);
    assert!(!app.choosing());
    assert_eq!(asked.borrow().len(), 1, "nothing asked the second time");
    assert!(!app.has_unsaved_work());
    app.request_close();
    assert!(app.dialog.is_none(), "a saved picture closes cleanly");
    assert!(app.effects.contains(&Effect::Exit));
    app.effects.clear();

    let mut second = app;
    second.run(Command::New);
    second.open_path(&path);
    second.tick(0);
    assert!(!second.status.is_trouble(), "{}", second.status.text());
    assert_ne!(
        second.image.pixel(30, 30),
        image::WHITE,
        "what was drawn came back"
    );
    assert!(
        !second.has_unsaved_work(),
        "an opened picture has not been drawn on yet"
    );

    second.open_path(&directory.join("nothing-here.png"));
    second.tick(0);
    assert!(
        second.status.is_trouble(),
        "a missing file is said out loud"
    );
}

/// A picture in a format Paint does not write opens like any other, and
/// saving it offers a PNG of the same name rather than PNG bytes under
/// the old ending.
#[test]
fn a_picture_in_another_format_opens_and_is_saved_as_a_png_beside_it() {
    let scratch = Directory::new("paint");
    let path = scratch.path.join("old.bmp");
    // One row of two pixels, red then blue, stored bottom-up as blue,
    // green, red, the way every bitmap is.
    let mut bitmap = Vec::from(*b"BM");
    for word in [62_u32, 0, 54, 40, 2, 1] {
        bitmap.extend_from_slice(&word.to_le_bytes());
    }
    bitmap.extend_from_slice(&1_u16.to_le_bytes());
    bitmap.extend_from_slice(&24_u16.to_le_bytes());
    bitmap.extend_from_slice(&[0; 24]);
    bitmap.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
    seeddesk_atomic_file::write(&path, &bitmap).expect("written");

    let (asked, _explorer) = file_explorer();
    let mut app = app();
    app.open_path(&path);
    app.tick(0);
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert_eq!((app.image.width(), app.image.height()), (2, 1));
    assert_eq!(app.image.pixel(0, 0), RED);
    assert_eq!(app.image.pixel(1, 0), BLUE);
    assert_eq!(app.document.path(), Some(path.as_path()));

    app.run(Command::Save);
    let question = asked
        .borrow()
        .last()
        .cloned()
        .expect("File Explorer was asked");
    assert_eq!(
        question.name(),
        "old",
        "File Explorer gives it the ending Paint writes"
    );
    assert_eq!(
        question.folder(),
        Some(scratch.path.as_path()),
        "beside the bitmap"
    );
}

#[test]
fn short_columns_click_only_the_setting_shown_and_describe_its_clipped_region() {
    for (width, height) in [(1100, 520), (560, 420)] {
        let mut app = app();
        app.resized(width, height, 1);
        app.choose_tool(Tool::Brush);
        for target in [Target::Size(16), Target::Opacity(50)] {
            app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(usize::MAX);
            app.reveal_column(target);
            let area = app.layout().area_of(target).unwrap();
            assert_eq!(area.intersect(app.layout().column_view), area);
            let mut expected = app.settings;
            match target {
                Target::Size(value) => expected.size = value,
                Target::Opacity(value) => expected.opacity = value,
                _ => unreachable!(),
            }
            click_at(
                &mut app,
                (f64::from(area.centre_x()), f64::from(area.centre_y())),
            );
            assert_eq!(app.settings, expected, "only the clicked setting changes");
            let clipped = app.layout().area_of(target).unwrap();
            let (x, y) = (f64::from(clipped.centre_x()), f64::from(clipped.centre_y()));
            assert_eq!(app.target_at(x, y), Some(target));
            let answer = crate::inspect::payload(&app, &app.text, x, y).unwrap();
            let node = answer.nodes.last().unwrap();
            assert_eq!(
                node.region.spans[0].rectangle,
                seeddesk_app_drawing::widget::SceneRect::from_logical(clipped)
            );
        }
        app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(
            app.layout().column_extent.furthest(),
        );
        let offset = app.column_scroll.offset();
        let toolbar = app
            .layout()
            .area_of(Target::Command(Command::ZoomIn))
            .unwrap();
        click_at(
            &mut app,
            (f64::from(toolbar.centre_x()), f64::from(toolbar.centre_y())),
        );
        assert_eq!(app.column_scroll.offset(), offset);
        app.run_window_command(
            100 + Tool::ALL
                .iter()
                .position(|tool| *tool == Tool::Select)
                .unwrap() as u32,
        );
        let chosen = app.layout().area_of(Target::Tool(Tool::Select)).unwrap();
        assert_eq!(chosen.intersect(app.layout().column_view), chosen);
    }
}
#[test]
fn dragging_a_short_column_thumb_reaches_the_last_setting() {
    for (width, height) in [(1100, 520), (560, 420)] {
        let mut app = app();
        app.resized(width, height, 1);
        app.choose_tool(Tool::Text);
        app.column_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(0);
        let bar = app.layout().column_bar;
        assert!(bar.is_shown());
        press_at(
            &mut app,
            (
                f64::from(bar.thumb.centre_x()),
                f64::from(bar.thumb.centre_y()),
            ),
        );
        event_at(
            &mut app,
            (
                f64::from(bar.track.centre_x()),
                f64::from(bar.track.bottom()),
            ),
            &motion(),
        );
        release_at(
            &mut app,
            (
                f64::from(bar.track.centre_x()),
                f64::from(bar.track.bottom()),
            ),
        );
        assert_eq!(
            app.column_scroll.offset(),
            app.layout().column_extent.furthest()
        );
        let target = Target::TextSize(app.layout().text_sizes.last().unwrap().0);
        assert!(app.layout().area_of(target).is_some());
    }
}
#[test]
fn every_tool_setting_is_reachable_in_a_short_column() {
    use seeddesk_ui::appearance;
    let appearance = AppearanceGuard::new();
    for size in appearance::TextSize::CHECKED {
        appearance.adopt_with(|s| s.preferences.text_size = size);
        let mut app = app();
        app.resized(560, 420, 1);
        let mut canvas = None;
        for tool in Tool::ALL {
            app.choose_tool(tool);
            let layout = app.layout();
            assert_eq!(layout.tools.len(), Tool::ALL.len());
            if let Some(previous) = canvas {
                assert_eq!(layout.canvas, previous);
            }
            canvas = Some(layout.canvas);
            let targets = layout
                .tools
                .iter()
                .map(|(tool, _)| Target::Tool(*tool))
                .chain(layout.sizes.iter().map(|(value, _)| Target::Size(*value)))
                .chain(
                    layout
                        .opacities
                        .iter()
                        .map(|(value, _)| Target::Opacity(*value)),
                )
                .chain(
                    layout
                        .tolerances
                        .iter()
                        .map(|(value, _)| Target::Tolerance(*value)),
                )
                .chain(
                    layout
                        .dashes
                        .iter()
                        .map(|(value, _)| Target::Dashes(*value)),
                )
                .chain(layout.edges.iter().map(|(value, _)| Target::Edge(*value)))
                .chain(
                    layout
                        .text_sizes
                        .iter()
                        .map(|(value, _)| Target::TextSize(*value)),
                )
                .chain(
                    layout
                        .selecting
                        .iter()
                        .map(|(value, _)| Target::Selecting(*value)),
                )
                .chain(
                    layout
                        .star_points
                        .iter()
                        .map(|(value, _)| Target::StarPoints(*value)),
                )
                .chain(
                    layout
                        .spray_amounts
                        .iter()
                        .map(|(value, _)| Target::SprayAmount(*value)),
                )
                .chain(layout.tilts.iter().map(|(value, _)| Target::Tilt(*value)))
                .chain((!layout.filled.is_empty()).then_some(Target::Filled))
                .collect::<Vec<_>>();
            for target in targets {
                app.reveal_column(target);
                let area = app.layout().area_of(target).unwrap();
                assert!(!area.is_empty());
                assert_eq!(area.intersect(app.layout().column_view), area);
                assert_eq!(
                    app.target_at(f64::from(area.centre_x()), f64::from(area.centre_y())),
                    Some(target)
                );
            }
            let zoom = app.placement().placed.scale();
            let column = app.layout().column;
            app.pointer_event(
                (f64::from(column.centre_x()), f64::from(column.centre_y())),
                &wheel(0, -100),
                seeddesk_ui::TextFieldModifiers::default(),
            );
            assert_eq!(app.column_scroll.offset(), 0);
            assert_eq!(
                app.placement().placed.scale(),
                zoom,
                "column wheel never zooms the picture"
            );
            let outside = app.layout().palette;
            assert!(!matches!(
                app.target_at(f64::from(outside.centre_x()), f64::from(outside.centre_y())),
                Some(Target::Tool(_) | Target::Size(_) | Target::Filled)
            ));
        }
    }
}

#[test]
fn editable_drafts_schedule_recovery_and_restore_the_base_and_input() {
    let mut lettered = app();
    let base = lettered.image.clone();
    lettered.begin_lettering((24, 30), true);
    Keyboard::new(&mut lettered).type_in(&mut lettered, "Still editing");
    assert!(
        !lettered.document.unsaved(),
        "a draft does not dirty the saved base"
    );
    let later = Instant::now() + std::time::Duration::from_secs(60);
    assert!(lettered.document.copy_due(later));
    lettered.keep_copy_if_due(later);
    lettered.document.flush();
    assert!(!lettered.document.copy_due(later));
    Keyboard::new(&mut lettered).type_in(&mut lettered, " these words");
    assert!(lettered.document.copy_due(later));
    let encoded = lettered.recovery_copy().encode().unwrap();
    let decoded = crate::recovery::Copy::decode(&encoded).unwrap();
    assert_eq!(
        decoded.image, base,
        "one base picture, with no flattened draft"
    );
    let mut recovered = app();
    recovered.recover(&document::Recovery {
        name: "draft".into(),
        path: None,
        bytes: encoded,
    });
    assert_eq!(recovered.image, lettered.image);
    assert_eq!(
        recovered.lettering.as_ref().unwrap().field.text(),
        "Still editing these words"
    );
    assert!(recovered.lettering.as_ref().unwrap().secondary);
    recovered.finish_lettering();
    recovered.undo_step();
    assert_eq!(
        recovered.image, base,
        "one undo takes all recovered lettering back"
    );
    lettered.cancel_lettering();
    assert_eq!(lettered.image, base);
    assert!(
        !lettered.document.copy_due(later),
        "a cancelled clean draft clears its copy"
    );

    let mut polygon = app();
    polygon.tool = Tool::Curve;
    polygon.polygon_press((20, 20), (20.0, 20.0), true);
    polygon.polygon.as_mut().unwrap().corners.push((120, 80));
    polygon.draft_changed();
    assert!(polygon.document.copy_due(later));
    let revision = polygon.document.revision();
    polygon.redraw_polygon(Some((500.0, 300.0)));
    assert_eq!(
        polygon.document.revision(),
        revision,
        "a prospective pointer corner is not input"
    );
    let bytes = polygon.recovery_copy().encode().unwrap();
    recovered.recover(&document::Recovery {
        name: "curve".into(),
        path: None,
        bytes,
    });
    assert_eq!(
        recovered.polygon.as_ref().unwrap().corners,
        [(20, 20), (120, 80)]
    );
    assert!(recovered.polygon.as_ref().unwrap().smooth);
    assert!(recovered.polygon.as_ref().unwrap().secondary);
    let unchanged = recovered.image.clone();
    let mut damaged = polygon.recovery_copy().encode().unwrap();
    damaged.push(1);
    recovered.recover(&document::Recovery {
        name: "damaged".into(),
        path: None,
        bytes: damaged,
    });
    assert_eq!(
        recovered.image, unchanged,
        "a rejected envelope adopts nothing"
    );
    recovered.cancel_polygon();
    assert_eq!(recovered.image, base);
}

#[test]
fn a_picture_a_crashed_window_had_not_saved_is_offered_back() {
    let mut crashed = app();
    crashed.settings.colour = RED;
    click(&mut crashed, 30, 30);
    let drawn = crashed.image.clone();
    crashed.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
    crashed.document.flush();
    crashed.document.finish_recovery_for_test();
    drop(crashed);

    let mut next = app();
    next.look_for_unsaved_work();
    next.document.flush_recovery_scan();
    let (title, answers) = asked(&next).expect("the picture is offered back");
    assert_eq!(title, "Recover unsaved work?");
    assert_eq!(answers, ["Discard", "Not now", "Recover"]);
    next.key(&named(Key::Enter));
    assert_eq!(next.image, drawn);
    assert!(next.has_unsaved_work(), "what came back is still unsaved");
    assert!(!next.status.is_trouble(), "{}", next.status.text());
}

#[test]
fn only_pictures_and_the_directories_that_reach_them_are_offered() {
    let filter = pictures();
    assert!(filter.offers_name("holiday.png"));
    assert!(filter.offers_name("HOLIDAY.PNG"));
    assert!(!filter.offers_name("notes.txt"));
    assert!(!filter.offers_everything());
}

#[test]
fn the_open_question_lists_the_pictures_saved_lately() {
    let (asked, _explorer) = file_explorer();
    let scratch = Directory::new("paint");
    let path = scratch.path.join("recent.png");
    let mut app = app();
    // Keep this caller fixture's initial Recent snapshot ready in its
    // scratch store; the shared reader tests control pending observations.
    app.document = Flow::keeping(
        document_kind(),
        document::Recent::at(scratch.path.join("recent.json")),
        document::Autosave::in_directory(None),
    );
    app.save_script = Some(app.document.script_saves_for_test());
    app.document.opened(&path);
    app.run(Command::Save);
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    app.run(Command::New);
    app.run(Command::Open);
    let question = asked
        .borrow()
        .last()
        .cloned()
        .expect("File Explorer was asked");
    let (place, recent) = question
        .places()
        .iter()
        .enumerate()
        .find(|(_, place)| place.label == "Recent files")
        .expect("the recent files are a place of the question's");
    assert_eq!(recent.items.len(), 1);
    assert_eq!(recent.items[0].label, "recent.png");
    let id = recent.items[0].id.clone();
    answer(&mut app, file_question::Answer::Item { place, id });
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert_eq!(app.document.path(), Some(path.as_path()));
}

#[test]
fn while_file_explorer_asks_the_window_waits_for_its_answer() {
    let (asked, _explorer) = file_explorer();
    let mut app = app();
    let before = app.image.clone();
    app.run(Command::Open);
    assert!(app.choosing());
    click(&mut app, 30, 30);
    assert_eq!(app.image, before, "nothing was drawn behind the question");
    app.run(Command::SaveAs);
    assert_eq!(asked.borrow().len(), 1, "one question at a time");
    answer(
        &mut app,
        file_question::Answer::Unavailable("Unlock the desktop first.".to_owned()),
    );
    assert!(!app.choosing());
    assert!(app.status.is_trouble());
    assert_eq!(app.status.text(), "Unlock the desktop first.");
}

#[test]
fn a_list_of_files_on_the_clipboard_opens_the_first_picture_in_it() {
    let scratch = Directory::new("paint");
    let path = scratch.path.join("a picture.png");
    let other = Image::new(16, 12, BLUE).expect("another picture");
    seeddesk_atomic_file::write(&path, formats::encode(&other).expect("encoded")).expect("written");
    let list =
        seeddesk_app_ui::file_exchange::uri_list(&[path.clone(), scratch.path.join("x.png")]);

    let mut app = app();
    app.pasted_files(format!("# a comment\r\n{list}").as_bytes());
    assert!(!app.status.is_trouble(), "{}", app.status.text());
    assert_eq!(app.image, other);
    assert_eq!(app.document.path(), Some(path.as_path()));

    app.pasted_files(b"file:///nowhere/at/all.png\n");
    assert!(
        app.status.is_trouble(),
        "a file that is not there is said out loud"
    );
    app.pasted_files(b"nothing that is a file at all");
    assert!(app.status.is_trouble());
}

#[test]
fn the_picture_is_fitted_to_the_window_until_somebody_says_otherwise() {
    let mut app = app();
    let area = app.layout().canvas;
    assert!(app.view.follows());
    // The starting picture is smaller than the window, so fitting it shows
    // it at its own size rather than blowing it up.
    assert_eq!(app.placement().zoom(), 1.0);

    // A picture larger than the window is shrunk to fit inside it, with
    // room for a handle on every side.
    app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
    let placement = app.placement();
    assert!(placement.zoom() < 1.0);
    let (left, top) = placement.origin();
    let shown = (4000.0 * placement.zoom(), 3000.0 * placement.zoom());
    assert!(shown.0 <= f64::from(area.width) - 40.0 + 1.0e-6);
    assert!(shown.1 <= f64::from(area.height) - 40.0 + 1.0e-6);
    assert!(left >= f64::from(area.x) + 19.0 && top >= f64::from(area.y) + 19.0);

    app.run(Command::ZoomActual);
    assert!(!app.view.follows());
    assert_eq!(app.placement().zoom(), 1.0);
    assert_eq!(app.status.text(), "Shown at its own size");
    app.run(Command::ZoomFit);
    assert!(app.view.follows() && app.placement().zoom() < 1.0);
    assert_eq!(app.status.text(), "Fitted to the window");

    let before = app.placement().zoom();
    app.resized(1600, 1000, 1);
    assert!(app.placement().zoom() > before);

    app.show_at(4.0);
    assert!(!app.view.follows());
    app.run(Command::New);
    assert!(app.view.follows());
    assert_eq!(app.placement().zoom(), 1.0);
}

#[test]
fn zooming_keeps_what_is_under_the_pointer_where_it_is() {
    let mut app = app();
    app.image = Image::new(2000, 1500, image::WHITE).expect("a large picture");
    let pointer = middle(&app);
    app.pointer_moved(pointer.0, pointer.1);
    let before = app.placement().image_point(pointer.0, pointer.1);
    app.run(Command::ZoomIn);
    let after = app.placement().image_point(pointer.0, pointer.1);
    assert!(
        (before.0 - after.0).abs() < 1.0,
        "{before:?} then {after:?}"
    );
    assert!((before.1 - after.1).abs() < 1.0);
    assert!(app.placement().zoom() > 1.0 / 1.0e9);
    assert!(app.status.text().starts_with("Showing at "));

    app.run(Command::ZoomActual);
    let area = app.layout().canvas;
    let pointer = (f64::from(area.x) + 130.0, f64::from(area.y) + 90.0);
    event_at(&mut app, pointer, &motion());
    let held = app.placement().image_point(pointer.0, pointer.1);
    app.run(Command::ZoomIn);
    let placement = app.placement();
    assert!((placement.zoom() - zoom_pan::STEP).abs() < 1.0e-9);
    let now = placement.window_point(held.0, held.1);
    assert!(
        (now.0 - pointer.0).abs() < 1.0e-6 && (now.1 - pointer.1).abs() < 1.0e-6,
        "{held:?} moved from {pointer:?} to {now:?}"
    );
    assert_eq!(app.status.text(), "Showing at 120%");
    app.pointer_moved(4.0, f64::from(area.y) + 4.0);
    let middle_of_room = area.middle();
    let held = app
        .placement()
        .image_point(middle_of_room.0, middle_of_room.1);
    app.run(Command::ZoomOut);
    let now = app.placement().window_point(held.0, held.1);
    assert!(
        (now.0 - middle_of_room.0).abs() < 1.0e-6 && (now.1 - middle_of_room.1).abs() < 1.0e-6,
        "{now:?}"
    );
}

#[test]
fn the_zoom_keys_answer_with_control_held_or_not() {
    let mut app = app();
    app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
    let fitted = app.placement().zoom();
    for control in [false, true] {
        app.key(&key('+', control));
        assert!((app.placement().zoom() - fitted * zoom_pan::STEP).abs() < 1.0e-9);
        app.key(&key('-', control));
        assert!((app.placement().zoom() - fitted).abs() < 1.0e-9);
        app.key(&key('=', control));
        assert!(app.placement().zoom() > fitted, "= shares a key with +");
        app.key(&key('0', control));
        assert_eq!(app.placement().zoom(), 1.0, "its own size");
        app.key(&key('9', control));
        assert!(app.view.follows(), "the whole of it");
        assert_eq!(app.placement().zoom(), fitted);
    }
    app.key(&key('l', false));
    assert_eq!(app.tool, Tool::Line);
    assert_eq!(app.placement().zoom(), fitted);
}

#[test]
fn the_room_around_the_picture_pushes_it_about_rather_than_drawing_on_it() {
    let mut app = app();
    app.image = Image::new(3000, 100, image::WHITE).expect("a long picture");
    app.run(Command::ZoomActual);
    let area = app.layout().canvas;
    let before = app.placement().origin();
    let outside = (f64::from(area.x) + 40.0, f64::from(area.bottom()) - 4.0);
    assert_eq!(app.target_at(outside.0, outside.1), Some(Target::Canvas));
    press_at(&mut app, outside);
    assert!(app.view.is_held());
    event_at(&mut app, (outside.0 + 60.0, outside.1), &motion());
    assert_eq!(app.view.cursor(), Some(CursorShape::Grabbing));
    release_at(&mut app, (outside.0 + 60.0, outside.1));
    assert!(!app.view.is_held());
    let moved = app.placement().origin();
    assert!(
        (moved.0 - before.0 - 60.0).abs() < 1.0e-6,
        "{before:?} {moved:?}"
    );
    assert!(
        (moved.1 - before.1).abs() < 1.0e-6,
        "a picture shorter than its room stays in its middle"
    );

    event_at(&mut app, outside, &motion());
    event_at(&mut app, outside, &button_down(BTN_RIGHT));
    event_at(&mut app, (outside.0 - 25.0, outside.1), &motion());
    event_at(
        &mut app,
        (outside.0 - 25.0, outside.1),
        &button_up(BTN_RIGHT),
    );
    let back = app.placement().origin();
    assert!(
        (back.0 - moved.0 + 25.0).abs() < 1.0e-6,
        "{moved:?} {back:?}"
    );
    assert!(!app.view.is_held());

    assert!(
        (0..3000)
            .step_by(7)
            .all(|x| app.image.pixel(x, 50) == image::WHITE),
        "and drew nothing"
    );
    assert!(!app.can_undo());
}

#[test]
fn the_arrows_push_the_picture_about_while_nothing_is_chosen() {
    let mut app = app();
    app.image = Image::new(4000, 3000, image::WHITE).expect("a large picture");
    app.run(Command::ZoomActual);
    let before = app.placement().origin();
    app.key(&named(Key::Right));
    let after = app.placement().origin();
    assert!(
        (after.0 - before.0 + 16.0).abs() < 1.0e-6,
        "{before:?} {after:?}"
    );
    let shifted = KeyPress {
        named: Some(Key::Down),
        modifiers: TextFieldModifiers {
            shift: true,
            ..TextFieldModifiers::default()
        },
        ..KeyPress::default()
    };
    app.key(&shifted);
    let lower = app.placement().origin();
    assert!(
        (lower.1 - after.1 + 160.0).abs() < 1.0e-6,
        "{after:?} {lower:?}"
    );
}

#[test]
fn room_added_before_the_picture_leaves_what_is_shown_where_it_was() {
    let mut app = app();
    app.image = Image::new(3000, 2000, image::WHITE).expect("a large picture");
    app.image.set(1500, 1000, RED);
    app.run(Command::ZoomActual);
    let shown = app.placement().window_point(1500.5, 1000.5);
    app.recanvas_to(Rect::new(-30, -20, 3030, 2020));
    assert_eq!(app.image.pixel(1530, 1020), RED);
    let now = app.placement().window_point(1530.5, 1020.5);
    assert!(
        (now.0 - shown.0).abs() < 1.0e-6 && (now.1 - shown.1).abs() < 1.0e-6,
        "{shown:?} then {now:?}"
    );
}

fn handle_grip(app: &App, handle: Handle) -> (f64, f64) {
    let area = app
        .placement()
        .handles()
        .into_iter()
        .find(|(each, _)| *each == handle)
        .map(|(_, area)| area)
        .unwrap_or_else(|| panic!("no {handle:?} handle to take hold of"));
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

pub(super) fn pull_handle(app: &mut App, handle: Handle, by: (f64, f64)) {
    let grip = handle_grip(app, handle);
    let zoom = app.placement().zoom();
    press_at(app, grip);
    release_at(app, (grip.0 + by.0 * zoom, grip.1 + by.1 * zoom));
}

fn marked_picture() -> Image {
    let mut image = Image::new(200, 150, image::WHITE).expect("a picture");
    image.set(0, 0, BLUE);
    image.set(199, 0, RED);
    image.set(0, 149, BLUE);
    image.set(199, 149, RED);
    image
}

#[test]
fn a_corner_of_the_picture_can_be_pulled_to_a_new_size() {
    let mut app = app();
    app.image = Image::new(200, 150, image::WHITE).expect("a picture");
    app.run(Command::ZoomActual);
    let grip = handle_grip(&app, Handle::BottomRight);
    press_at(&mut app, grip);
    let target = (grip.0 + 100.0, grip.1 + 75.0);
    app.pointer_moved(target.0, target.1);
    assert!(
        matches!(app.drag, Some(Drag::Resize { area, .. }) if area == Rect::new(0, 0, 300, 225)),
        "the drag did not follow the pointer: {:?}",
        app.drag
    );
    release_at(&mut app, target);
    assert_eq!((app.image.width(), app.image.height()), (300, 225));
    assert!(app.can_undo());
}

#[test]
fn clicking_a_handle_without_carrying_it_anywhere_leaves_the_picture_alone() {
    let mut app = app();
    app.image = marked_picture();
    app.run(Command::ZoomActual);
    // A handle stands beside the edge it moves rather than on it, so a
    // click that goes nowhere must not drag the edge over to the pointer.
    for handle in Handle::ALL {
        let grip = handle_grip(&app, handle);
        click_at(&mut app, grip);
        assert_eq!(
            (app.image.width(), app.image.height()),
            (200, 150),
            "clicking the {handle:?} handle moved an edge"
        );
    }
    assert!(!app.can_undo(), "and none of them cost a step of history");
}

#[test]
fn pulling_an_edge_out_adds_white_and_leaves_the_picture_alone() {
    let mut app = app();
    app.image = marked_picture();
    app.run(Command::ZoomActual);
    pull_handle(&mut app, Handle::Right, (60.0, 0.0));
    assert_eq!((app.image.width(), app.image.height()), (260, 150));
    assert_eq!(app.image.pixel(0, 0), BLUE);
    assert_eq!(app.image.pixel(199, 0), RED);
    assert_eq!(app.image.pixel(199, 149), RED);
    assert_eq!(app.image.pixel(200, 0), image::WHITE);
    assert_eq!(app.image.pixel(259, 149), image::WHITE);

    pull_handle(&mut app, Handle::Bottom, (0.0, 50.0));
    assert_eq!((app.image.width(), app.image.height()), (260, 200));
    assert_eq!(app.image.pixel(199, 149), RED);
    assert_eq!(app.image.pixel(199, 150), image::WHITE);
}

#[test]
fn pulling_the_near_edges_out_adds_room_before_the_picture() {
    let mut app = app();
    app.image = marked_picture();
    app.run(Command::ZoomActual);
    pull_handle(&mut app, Handle::TopLeft, (-20.0, -10.0));
    assert_eq!((app.image.width(), app.image.height()), (220, 160));
    assert_eq!(app.image.pixel(0, 0), image::WHITE, "the room it added");
    assert_eq!(app.image.pixel(19, 9), image::WHITE);
    assert_eq!(app.image.pixel(20, 10), BLUE, "the old corner");
    assert_eq!(app.image.pixel(219, 159), RED, "and the far one");
}

#[test]
fn pulling_an_edge_in_cuts_pixels_away_rather_than_squashing_them() {
    let mut app = app();
    app.image = marked_picture();
    app.image.set(30, 20, RED);
    app.run(Command::ZoomActual);
    pull_handle(&mut app, Handle::Left, (25.0, 0.0));
    assert_eq!((app.image.width(), app.image.height()), (175, 150));
    assert_eq!(
        app.image.pixel(5, 20),
        RED,
        "the mark was carried over as it stood, not resampled"
    );
    assert_eq!(app.image.pixel(174, 0), RED, "and the far edge stayed put");

    pull_handle(&mut app, Handle::Bottom, (0.0, -50.0));
    assert_eq!((app.image.width(), app.image.height()), (175, 100));
    assert_eq!(app.image.pixel(5, 20), RED);
}

#[test]
fn a_canvas_pulled_about_carries_the_selection_with_it_and_can_be_undone() {
    let mut app = app();
    app.image = marked_picture();
    app.run(Command::ZoomActual);
    app.selection = Some(Rect::new(10, 10, 40, 30));
    pull_handle(&mut app, Handle::TopLeft, (-20.0, -20.0));
    assert_eq!(
        app.selection,
        Some(Rect::new(30, 30, 40, 30)),
        "the selection did not move with the pixels under it"
    );
    assert!(app.can_undo());
    app.run(Command::Undo);
    assert_eq!((app.image.width(), app.image.height()), (200, 150));
    assert_eq!(app.image.pixel(0, 0), BLUE);
}

#[test]
fn a_handle_never_pulls_an_edge_past_the_one_facing_it() {
    let mut app = app();
    app.image = Image::new(200, 150, image::WHITE).expect("a picture");
    app.run(Command::ZoomActual);
    assert_eq!(
        app.pulled_canvas(Handle::Right, (-400.0, 0.0)),
        Rect::new(0, 0, 1, 150)
    );
    assert_eq!(
        app.pulled_canvas(Handle::Bottom, (0.0, -400.0)),
        Rect::new(0, 0, 200, 1)
    );
    assert_eq!(
        app.pulled_canvas(Handle::BottomRight, (2.0e9, 2.0e9)),
        Rect::new(0, 0, image::MAX_DIMENSION, image::MAX_DIMENSION)
    );
    assert_eq!(
        app.pulled_canvas(Handle::TopLeft, (-2.0e9, -2.0e9)),
        Rect::new(
            200 - image::MAX_DIMENSION,
            150 - image::MAX_DIMENSION,
            image::MAX_DIMENSION,
            image::MAX_DIMENSION
        )
    );
    // A canvas that many pixels is more than Paint holds altogether, and
    // saying so is what happens rather than a picture appearing.
    app.recanvas_to(Rect::new(0, 0, image::MAX_DIMENSION, image::MAX_DIMENSION));
    assert_eq!((app.image.width(), app.image.height()), (200, 150));
    assert!(app.status.is_trouble());
}

#[test]
fn every_tool_has_a_key_and_every_command_a_shortcut_that_reaches_it() {
    let mut app = app();
    for tool in Tool::ALL {
        app.key(&key(tool.shortcut(), false));
        assert_eq!(
            app.tool, tool,
            "{:?} is not reached by its own letter",
            tool
        );
    }
    app.key(&key('a', true));
    assert_eq!(app.selection, Some(app.image.bounds()));
    app.key(&key('r', true));
    assert!(matches!(
        app.dialog.as_ref().map(|dialog| dialog.panel),
        Some(Panel::Resize)
    ));
    app.key(&named(Key::Escape));
    app.key(&key('v', true));
    assert!(app
        .effects
        .contains(&Effect::RequestPaste(app.paste_context())));
    // The shape toggle has a key of its own, because a short window has no
    // room to draw its button.
    assert!(!app.settings.filled);
    app.key(&key('x', false));
    assert!(app.settings.filled);
    app.key(&key('x', false));
    assert!(!app.settings.filled);
    app.settings.size = SIZES[0];
    app.key(&key(']', false));
    assert_eq!(app.settings.size, SIZES[1]);
    app.key(&key('[', false));
    app.key(&key('[', false));
    assert_eq!(app.settings.size, SIZES[0], "and it stops at the smallest");
}

#[test]
fn what_a_command_cannot_do_it_does_not_offer() {
    let mut app = app();
    assert!(!app.enabled(Command::Undo));
    assert!(!app.enabled(Command::Crop));
    assert!(!app.enabled(Command::Cut));
    app.selection = Some(Rect::new(0, 0, 10, 10));
    assert!(app.enabled(Command::Crop) && app.enabled(Command::Cut));
    app.selection = None;
    app.run(Command::Crop);
    assert_eq!(
        (app.image.width(), app.image.height()),
        (DEFAULT_WIDTH, DEFAULT_HEIGHT)
    );
}

#[test]
fn history_counts_a_known_mask_once_for_each_step_even_when_shared() {
    let mut app = app();
    app.image = Image::new(4, 3, BLUE).unwrap();
    app.image.set(1, 1, RED);
    let mask = Arc::new(app.image.flood_area(1, 1, 0).unwrap());
    assert_eq!(mask.bytes(), 1, "the one pixel it holds");
    assert_eq!(app.image.bytes(), 48);
    app.selection = Some(mask.bounds());
    app.shape = Some(mask.clone());
    app.remember_now();
    assert_eq!(app.history.bytes(), 49);
    app.remember_now();
    assert_eq!(
        app.history.bytes(),
        98,
        "shared membership counts once per retained step"
    );
    assert!(app
        .history
        .retained()
        .all(|step| Arc::ptr_eq(step.shape.as_ref().unwrap(), &mask)));
}

#[test]
fn retracting_a_flipped_irregular_lift_restores_its_mask_for_copy() {
    for undo in [false, true] {
        for retain_origin in [false, true] {
            let mut app = app();
            app.image = Image::new(16, 16, BLUE).unwrap();
            for (x, y) in [(4, 4), (5, 4), (4, 5)] {
                app.image.set(x, y, RED);
            }
            app.choose_tool(Tool::Select);
            app.settings.selecting = Selecting::Shape;
            click(&mut app, 4, 4);
            let mask = app.shape.clone().unwrap();
            app.run(Command::Copy);
            let original = offered(&app);
            assert_eq!(original.pixel(1, 1), image::TRANSPARENT);
            app.run(Command::FlipAcross);
            assert!(app.floating.as_ref().unwrap().lifted.is_some());
            if !retain_origin {
                app.floating.as_mut().unwrap().origin = None;
            }
            if undo {
                app.run(Command::Undo);
            } else {
                app.key(&named(Key::Escape));
            }
            assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &mask));
            app.run(Command::Copy);
            assert!(
                offered(&app) == original,
                "only the original irregular pixels are copied"
            );
        }
    }
}

fn same_shape(a: &FloodArea, b: &FloodArea) -> bool {
    a.parts() == b.parts()
}

#[test]
fn a_recovered_lifted_shape_keeps_its_exact_membership() {
    for flip in [false, true] {
        for put_back in [false, true] {
            let mut app = app();
            app.image = Image::new(16, 16, BLUE).unwrap();
            for (x, y) in [(4, 4), (5, 4), (4, 5)] {
                app.image.set(x, y, RED);
            }
            app.choose_tool(Tool::Select);
            app.settings.selecting = Selecting::Shape;
            click(&mut app, 4, 4);
            let mask = app.shape.clone().unwrap();
            app.run(Command::Copy);
            let original = offered(&app);
            if flip {
                app.run(Command::FlipAcross);
            } else {
                assert!(app.lift_selection(mask.bounds()));
            }
            app.floating.as_mut().unwrap().x += 6;
            let carried = app.shape.clone();
            let bytes = app.recovery_copy().encode().unwrap();

            let mut recovered = super::tests::app();
            recovered.recover(&document::Recovery {
                name: "moved".into(),
                path: None,
                bytes,
            });
            assert!(recovered.floating.as_ref().unwrap().lifted.is_some());
            match (&carried, &recovered.shape) {
                (Some(carried), Some(shape)) => assert!(same_shape(carried, shape)),
                (None, None) => assert!(flip, "only a turned piece carries no shape"),
                _ => panic!("the carried shape changed"),
            }
            if put_back {
                recovered.key(&named(Key::Escape));
            } else {
                recovered.run(Command::Undo);
            }
            assert!(recovered.floating.is_none());
            assert!(same_shape(recovered.shape.as_ref().unwrap(), &mask));
            assert_eq!(recovered.selection, Some(mask.bounds()));
            recovered.run(Command::Copy);
            assert!(
                offered(&recovered) == original,
                "only the original irregular pixels are copied"
            );
        }
    }
}

#[test]
fn a_legacy_recovered_lift_comes_back_as_its_box() {
    let mut app = app();
    app.image = Image::new(16, 16, BLUE).unwrap();
    app.image.set(4, 4, RED);
    app.image.set(5, 4, RED);
    app.choose_tool(Tool::Select);
    app.settings.selecting = Selecting::Shape;
    click(&mut app, 4, 4);
    let area = app.shape.as_ref().unwrap().bounds();
    assert!(app.lift_selection(area));
    let mut copy = app.recovery_copy();
    copy.shape = None;
    copy.origin_shape = None;
    let bytes = copy.encode().unwrap();
    let mut recovered = super::tests::app();
    recovered.recover(&document::Recovery {
        name: "older".into(),
        path: None,
        bytes,
    });
    recovered.key(&named(Key::Escape));
    // Nothing invents the shape an older copy never held.
    assert!(recovered.shape.is_none());
    assert_eq!(recovered.selection, Some(area));
}

#[test]
fn the_history_does_not_grow_without_end() {
    let mut app = app();
    app.image = Image::new(64, 64, image::WHITE).expect("a small picture");
    for step in 0..MAX_HISTORY_STEPS + 10 {
        app.remember_now();
        app.image.set(step as i32 % 64, 0, RED);
    }
    assert!(
        app.history.undo_steps() <= MAX_HISTORY_STEPS + 1,
        "{}",
        app.history.undo_steps()
    );
    assert!(app.history.bytes() <= MAX_HISTORY_BYTES);
}

#[test]
fn a_colour_is_named_the_way_somebody_would_write_it_down() {
    assert_eq!(colour_name(0xff2e_3440), "#2e3440");
    assert_eq!(colour_name(image::TRANSPARENT), "nothing at all");
}

#[test]
fn pointing_at_the_window_answers_what_stands_there() {
    let app = app();
    let layout = app.layout();
    let button = layout.commands[0].1;
    assert_eq!(
        app.target_at(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0),
        Some(Target::Command(layout.commands[0].0))
    );
    let inside = middle(&app);
    assert_eq!(app.target_at(inside.0, inside.1), Some(Target::Picture));
    assert_eq!(
        app.target_at(-4.0, 10.0),
        None,
        "outside the window, nothing"
    );
    assert_eq!(
        app.target_at(
            f64::from(layout.status.x) + 1.0,
            f64::from(layout.status.y) + 1.0
        ),
        None,
        "the status line itself is not a control"
    );
}

fn rest_on(app: &mut App, area: Rect) {
    app.pointer_moved(
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
}

#[test]
fn a_button_is_named_only_once_the_pointer_has_stopped_on_it() {
    let mut app = app();
    let (tool, brush) = *app
        .layout()
        .tools
        .iter()
        .find(|(tool, _)| *tool == Tool::Brush)
        .expect("the brush has a button");
    rest_on(&mut app, brush);
    app.tick(1_000);
    assert_eq!(
        app.tip(),
        None,
        "a pointer arriving is not a pointer resting"
    );
    app.repaint.take();
    app.tick(1_000 + TIP_DELAY_MS - 1);
    assert_eq!(app.tip(), None, "and it is not answered a moment early");
    assert_eq!(
        app.repaint,
        Repaint::default(),
        "nor is anything redrawn for saying nothing"
    );
    app.tick(1_000 + TIP_DELAY_MS);
    let tip = app.tip().expect("a pointer that has stopped is answered");
    assert!(
        app.repaint.is_whole(),
        "the window has to be repainted to show it"
    );
    assert_eq!(tip.anchor, brush);
    assert_eq!(tip.name, format!("{} (B)", tool.label()));
    assert_eq!(tip.detail, tool.hint());

    let (_, eraser) = *app
        .layout()
        .tools
        .iter()
        .find(|(tool, _)| *tool == Tool::Eraser)
        .expect("the eraser has a button");
    rest_on(&mut app, eraser);
    app.tick(2_000);
    assert_eq!(app.tip(), None);
    app.tick(2_000 + TIP_DELAY_MS);
    assert_eq!(
        app.tip().expect("the next button is answered too").anchor,
        eraser
    );

    let middle = middle(&app);
    app.pointer_moved(middle.0, middle.1);
    app.tick(3_000);
    assert_eq!(app.tip(), None, "the picture is not a button");
    app.pointer_left();
    app.tick(9_000);
    assert_eq!(app.tip(), None);
}

#[test]
fn nothing_is_named_while_somebody_is_in_the_middle_of_doing_it() {
    let mut app = app();
    let (_, button) = app.layout().commands[0];
    rest_on(&mut app, button);
    app.tick(0);
    app.tick(TIP_DELAY_MS);
    assert!(app.tip().is_some(), "a rested pointer is answered");

    app.pointer_pressed(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0, false);
    app.tick(TIP_DELAY_MS * 2);
    assert_eq!(app.tip(), None);
    app.pointer_released(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0, 0);

    // A panel takes the whole window, so nothing behind it is named.
    app.run(Command::Resize);
    rest_on(&mut app, button);
    app.tick(10_000);
    app.tick(10_000 + TIP_DELAY_MS);
    assert_eq!(app.tip(), None, "a button behind a panel is not offered");
}

#[test]
fn every_control_that_is_named_says_something_a_person_can_use() {
    // What each of these says is the words the buttons used to carry, so
    // none of them may be empty and every one has to name a real box.
    let mut app = app();
    app.choose_tool(Tool::Rectangle);
    let layout = app.layout();
    let mut targets: Vec<Target> = layout
        .commands
        .iter()
        .chain(layout.zoom.iter())
        .map(|(command, _)| Target::Command(*command))
        .collect();
    targets.extend(layout.tools.iter().map(|(tool, _)| Target::Tool(*tool)));
    targets.extend(layout.sizes.iter().map(|(size, _)| Target::Size(*size)));
    targets.push(Target::Filled);
    for target in targets {
        let area = layout.area_of(target).expect("the control has a box");
        rest_on(&mut app, area);
        assert_eq!(app.hover, Some(target), "{target:?} is not where it says");
        app.tick(0);
        app.tick(TIP_DELAY_MS);
        let tip = app
            .tip()
            .unwrap_or_else(|| panic!("{target:?} says nothing"));
        assert_eq!(tip.anchor, area);
        assert!(!tip.name.is_empty(), "{target:?} has no name");
        assert!(tip.detail.len() > tip.name.len(), "{target:?}: {tip:?}");
    }
    let filled = layout.area_of(Target::Filled).expect("a toggle");
    rest_on(&mut app, filled);
    app.tick(20_000);
    app.tick(20_000 + TIP_DELAY_MS);
    let outlined = app.tip().expect("the toggle is named");
    app.settings.filled = true;
    let now_filled = app.tip().expect("and named the other way round too");
    assert_ne!(outlined.name, now_filled.name);
    assert_ne!(outlined.detail, now_filled.detail);
}

#[test]
fn dragging_from_inside_a_selection_carries_that_part_of_the_picture_about() {
    let mut app = app();
    app.secondary = BLUE;
    app.settings.colour = RED;
    app.image
        .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(100, 100, 40, 40));
    press(&mut app, 110, 110);
    moved(&mut app, 130, 130);

    let floating = app.floating.as_ref().expect("the selection was lifted");
    assert_eq!((floating.x, floating.y), (120, 120));
    assert_eq!(floating.image.pixel(5, 5), RED, "it carried its pixels");
    assert_eq!(
        floating.lifted,
        Some(Rect::new(100, 100, 40, 40)),
        "and it knows where it came from"
    );
    assert_eq!(
        app.image.pixel(105, 105),
        BLUE,
        "what it was lifted off is the second colour"
    );
    release(&mut app, 130, 130);

    app.key(&named(Key::Enter));
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(125, 125), RED);
    assert_eq!(app.image.pixel(105, 105), BLUE);
}

fn piece_handle(app: &App, which: Handle) -> (f64, f64) {
    let piece = app.piece().expect("there is a piece to pull");
    let area = app
        .placement()
        .piece_handles(piece)
        .into_iter()
        .find(|(handle, _)| *handle == which)
        .map(|(_, area)| area)
        .expect("the handle is laid out");
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

#[test]
fn a_flip_turns_over_what_floats_or_is_selected_and_otherwise_the_whole_picture() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 10, 10);
    let mut pasted = Image::new(4, 2, RED).expect("a picture");
    pasted
        .fill(Rect::new(2, 0, 2, 2), BLUE, image::Paint::Replace)
        .unwrap();
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    app.run(Command::FlipAcross);
    let floating = app.floating.as_ref().expect("it still floats");
    assert_eq!(floating.image.pixel(0, 0), BLUE);
    assert_eq!(floating.image.pixel(3, 0), RED);
    let corner = (floating.x, floating.y);
    app.key(&named(Key::Enter));
    assert_eq!(app.image.pixel(corner.0, corner.1), BLUE);

    app.image
        .fill(Rect::new(100, 100, 10, 5), RED, image::Paint::Replace)
        .unwrap();
    app.image
        .fill(Rect::new(100, 105, 10, 5), BLUE, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(100, 100, 10, 10));
    app.key(&key('u', true));
    assert!(app.floating.is_some(), "the turned selection floats");
    app.key(&named(Key::Enter));
    assert_eq!(app.image.pixel(102, 102), BLUE);
    assert_eq!(app.image.pixel(102, 107), RED);
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(102, 102), RED);
    assert_eq!(app.image.pixel(102, 107), BLUE);

    app.selection = None;
    let before = app.image.clone();
    app.key(&key('h', true));
    assert_eq!(app.image, before.flipped(Flip::Across).unwrap());
    app.run(Command::Undo);
    assert_eq!(app.image, before);
}

#[test]
fn pulling_the_handles_of_a_pasted_picture_resizes_it_before_it_lands() {
    let mut app = app();
    app.settings.colour = RED;
    click(&mut app, 10, 10);
    let pasted = Image::new(40, 20, BLUE).expect("a picture");
    app.pasted_image(&formats::encode(&pasted).expect("it encodes"));
    let floating = app.floating.as_mut().expect("it floats");
    (floating.x, floating.y) = (100, 100);
    let zoom = app.placement().zoom();

    let start = piece_handle(&app, Handle::BottomRight);
    assert_eq!(
        app.target_at(start.0, start.1),
        Some(Target::PieceHandle(Handle::BottomRight))
    );
    press_at(&mut app, start);
    release_at(&mut app, (start.0 + 40.0 * zoom, start.1 + 20.0 * zoom));
    let floating = app.floating.as_ref().expect("it still floats");
    assert_eq!(floating.bounds(), Rect::new(100, 100, 80, 40));
    assert_eq!(floating.image.pixel(75, 35), BLUE);

    let start = piece_handle(&app, Handle::Right);
    press_at(&mut app, start);
    release_at(&mut app, (start.0 - 30.0 * zoom, start.1));
    assert_eq!(
        app.floating.as_ref().expect("it floats").bounds(),
        Rect::new(100, 100, 50, 40)
    );

    let start = piece_handle(&app, Handle::TopLeft);
    press_at(&mut app, start);
    release_at(&mut app, (start.0 + 25.0 * zoom, start.1 + 20.0 * zoom));
    assert_eq!(
        app.floating.as_ref().expect("it floats").bounds(),
        Rect::new(125, 120, 25, 20)
    );

    app.key(&named(Key::Enter));
    assert!(app.floating.is_none());
    assert_eq!(app.selection, Some(Rect::new(125, 120, 25, 20)));
    assert_eq!(app.image.pixel(140, 130), BLUE);
    assert_eq!(app.image.pixel(110, 110), image::WHITE);
}

#[test]
fn a_selection_pulled_by_a_handle_is_lifted_and_resized_and_a_click_on_one_changes_nothing() {
    let mut app = app();
    app.secondary = image::WHITE;
    app.image
        .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(100, 100, 40, 40));
    let before = app.image.clone();
    let zoom = app.placement().zoom();

    let corner = piece_handle(&app, Handle::BottomRight);
    click_at(&mut app, corner);
    assert!(app.floating.is_none(), "a click on a handle lifted it");
    assert_eq!(app.image, before);
    assert_eq!(app.selection, Some(Rect::new(100, 100, 40, 40)));

    press_at(&mut app, corner);
    release_at(&mut app, (corner.0 + 40.0 * zoom, corner.1 + 40.0 * zoom));
    let floating = app.floating.as_ref().expect("it was lifted");
    assert_eq!(floating.bounds(), Rect::new(100, 100, 80, 80));
    app.key(&named(Key::Enter));
    assert_eq!(app.image.pixel(170, 170), RED);
    app.run(Command::Undo);
    assert_eq!(app.image, before, "one undo takes the whole resize back");

    // A piece shown smaller than a handle keeps its corners, but has no
    // room halfway along a side for more; and another tool in hand
    // leaves a selection without any.
    let tiny: Vec<Handle> = app
        .placement()
        .piece_handles(Rect::new(100, 100, 3, 3))
        .into_iter()
        .map(|(handle, _)| handle)
        .collect();
    assert_eq!(
        tiny,
        [
            Handle::TopLeft,
            Handle::TopRight,
            Handle::BottomLeft,
            Handle::BottomRight
        ]
    );
    app.selection = Some(Rect::new(100, 100, 40, 40));
    app.choose_tool(Tool::Brush);
    assert_eq!(app.piece(), None);
}

#[test]
fn a_piece_keeps_a_pixel_however_far_it_is_pulled_and_a_corner_keeps_its_proportions() {
    let from = Rect::new(10, 10, 40, 20);
    assert_eq!(
        pulled_piece(Handle::BottomRight, from, (0.0, 0.0), false),
        from
    );
    assert_eq!(
        pulled_piece(Handle::TopLeft, from, (20.0, 10.0), false),
        Rect::new(30, 20, 20, 10)
    );
    let pulled = pulled_piece(Handle::BottomRight, from, (40.0, 0.0), false);
    assert_eq!(pulled.width, pulled.height * 2);
    assert_eq!((pulled.x, pulled.y), (10, 10));
    assert_eq!(
        pulled_piece(Handle::Bottom, from, (3.0, 5.0), false),
        Rect::new(10, 10, 40, 25)
    );
    assert_eq!(
        pulled_piece(Handle::Left, from, (100.0, 7.0), false),
        Rect::new(49, 10, 1, 20)
    );
    let tiny = pulled_piece(Handle::BottomRight, from, (-500.0, -500.0), false);
    assert!(tiny.width >= 1 && tiny.height >= 1, "{tiny:?}");
}

#[test]
fn resizing_and_finishing_a_scaled_piece_keep_faint_straight_colour() {
    for colour in [0x0140_0000, 0x8001_0000] {
        let original = Image::new(2, 1, colour).unwrap();
        let mut app = app();
        app.image = original.clone();
        app.resize_to(1, 1);
        assert_eq!(app.image.pixel(0, 0), colour);
        app.floating = Some(plain_floating(original.clone(), 0, 0));
        assert!(app.scale_floating(&original, original.bounds(), Rect::new(0, 0, 1, 1), true));
        assert_eq!(app.floating.as_ref().unwrap().image.pixel(0, 0), colour);
    }
}

#[test]
fn a_large_piece_follows_the_pointer_sampled_and_lands_resampled() {
    let mut app = app();
    let mut original = Image::new(600, 500, RED).expect("a large piece");
    original
        .fill(Rect::new(0, 0, 300, 500), BLUE, image::Paint::Replace)
        .unwrap();
    let from = original.bounds();
    app.floating = Some(plain_floating(original.clone(), 0, 0));
    let area = Rect::new(0, 0, 610, 505);
    assert!(app.scale_floating(&original, from, area, false));
    assert_eq!(
        app.floating.as_ref().expect("it floats").image,
        original.sampled(610, 505).expect("sampled")
    );
    assert!(app.scale_floating(&original, from, area, true));
    assert_eq!(
        app.floating.as_ref().expect("it floats").image,
        original.resampled(610, 505).expect("resampled")
    );
}

#[test]
fn a_click_inside_a_selection_keeps_it_rather_than_dropping_it() {
    let mut app = app();
    app.choose_tool(Tool::Select);
    let chosen = Rect::new(100, 100, 60, 60);
    app.selection = Some(chosen);
    let before = app.image.clone();
    click(&mut app, 120, 120);
    assert_eq!(app.selection, Some(chosen), "the selection was dropped");
    assert!(app.floating.is_none(), "a click alone lifted the picture");
    assert_eq!(app.image, before, "a click alone changed the picture");
    click(&mut app, 300, 300);
    assert_eq!(app.selection, None);
}

#[test]
fn a_shape_chosen_with_one_click_moves_and_copies_without_the_box_round_it() {
    const SKY: u32 = 0xff40_80c0;
    const SEA: u32 = 0xff20_4060;
    let mut app = app();
    app.image
        .fill(Rect::new(0, 0, 800, 350), SKY, image::Paint::Replace)
        .unwrap();
    app.image
        .fill(Rect::new(0, 350, 800, 250), SEA, image::Paint::Replace)
        .unwrap();
    app.image
        .ellipse(
            Rect::new(300, 200, 100, 100),
            0.0,
            0.0,
            RED,
            image::Paint::Over,
        )
        .unwrap();
    let select = app
        .layout()
        .area_of(Target::Tool(Tool::Select))
        .expect("a select button");
    click_at(&mut app, centre_of(select));
    let layout = app.layout();
    let (_, shape) = *layout
        .selecting
        .iter()
        .find(|(selecting, _)| *selecting == Selecting::Shape)
        .expect("shapes are offered");
    assert!(layout.tolerances.iter().all(|(_, area)| area.y > shape.y));
    click_at(&mut app, centre_of(shape));
    assert_eq!(app.settings.selecting, Selecting::Shape);
    assert!(
        app.status.text().contains("shapes"),
        "{}",
        app.status.text()
    );

    click(&mut app, 350, 250);
    let chosen = app.selection.expect("the disc was chosen");
    assert!(chosen.holds_pixel(301, 250) && chosen.holds_pixel(398, 250));
    assert!(!chosen.holds_pixel(296, 250) && !chosen.holds_pixel(350, 304));
    assert!(app.chosen_shape().is_some());
    assert!(app.floating.is_none(), "a click alone lifted the disc");

    app.run(Command::Copy);
    let copied = offered(&app);
    assert_eq!(
        copied.pixel(0, 0),
        image::TRANSPARENT,
        "a corner of sky came too"
    );
    assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);

    press(&mut app, 350, 250);
    moved(&mut app, 350, 350);
    release(&mut app, 350, 450);
    app.key(&named(Key::Enter));
    assert!(app.floating.is_none());
    assert_eq!(
        app.image.pixel(350, 250),
        image::WHITE,
        "the hole is the second colour"
    );
    assert_eq!(
        app.image.pixel(303, 203),
        SKY,
        "the corners of its box went with it"
    );
    assert_eq!(app.image.pixel(350, 450), RED);
    assert_eq!(
        app.image.pixel(303, 403),
        SEA,
        "it brought sky down with it"
    );
    assert_eq!(app.selection, Some(chosen.offset(0, 200)));
    assert!(app.chosen_shape().is_some());

    let moved_shape = app.shape.clone().expect("moved mask");
    app.run(Command::Undo);
    assert_eq!(app.selection, Some(chosen));
    let restored = app.shape.clone().expect("original mask");
    assert!(!Arc::ptr_eq(&restored, &moved_shape));
    assert!(app.chosen_shape().expect("restored shape").share(350, 250) > 0);
    app.run(Command::Copy);
    assert_eq!(offered(&app).pixel(0, 0), image::TRANSPARENT);
    app.run(Command::Redo);
    assert_eq!(app.selection, Some(chosen.offset(0, 200)));
    assert!(Arc::ptr_eq(app.shape.as_ref().unwrap(), &moved_shape));
    app.run(Command::Undo);
    for command in [Command::Delete, Command::Cut] {
        let before = app.image.clone();
        app.run(command);
        if command == Command::Cut {
            assert_eq!(app.image, before, "Cut waits for publication");
            let Some(Effect::OfferClipboard(id)) = app.effects.pop() else {
                panic!("Cut offered its captured picture");
            };
            let copied = offered(&app);
            assert_eq!(copied.pixel(0, 0), image::TRANSPARENT);
            assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);
            app.clipboard_offered(id, true);
        }
        assert_eq!(app.image.pixel(303, 203), SKY);
        assert_eq!(app.image.pixel(350, 250), image::WHITE);
        app.run(Command::Undo);
        assert!(app.chosen_shape().is_some());
    }
    app.remember_now();
    assert!(Arc::ptr_eq(
        app.history.newest().unwrap().shape.as_ref().unwrap(),
        &restored
    ));
    assert_eq!(
        restored.bytes(),
        (restored.bounds().width * restored.bounds().height) as usize,
        "a chosen shape keeps its own box, not the picture's"
    );

    let (_, boxed) = *app
        .layout()
        .selecting
        .iter()
        .find(|(selecting, _)| *selecting == Selecting::Box)
        .expect("boxes are offered");
    click_at(&mut app, centre_of(boxed));
    press(&mut app, 500, 100);
    moved(&mut app, 550, 120);
    release(&mut app, 600, 150);
    assert!(app.selection.is_some());
    assert!(app.chosen_shape().is_none());
    assert!(app.shape.is_none(), "a box must release the previous mask");
}

#[test]
fn transparent_shape_clear_cut_and_move_erase_only_the_shape() {
    for command in [Some(Command::Delete), Some(Command::Cut), None] {
        let mut app = app();
        app.image = Image::new(80, 80, BLUE).unwrap();
        app.image
            .ellipse(Rect::new(10, 10, 20, 20), 0.0, 0.0, RED, image::Paint::Over)
            .unwrap();
        app.secondary = image::TRANSPARENT;
        app.settings.tolerance = 0;
        app.choose_tool(Tool::Select);
        app.settings.selecting = Selecting::Shape;
        app.choose_shape((20, 20));
        app.drag = None;
        let original = app.image.clone();
        if let Some(command) = command {
            app.run(command);
            if command == Command::Cut {
                assert_eq!(app.image, original, "Cut waits for publication");
                let Some(Effect::OfferClipboard(id)) = app.effects.pop() else {
                    panic!("Cut offered its captured picture");
                };
                let copied = offered(&app);
                assert_eq!(copied.pixel(0, 0), image::TRANSPARENT);
                assert_eq!(copied.pixel(copied.width() / 2, copied.height() / 2), RED);
                app.clipboard_offered(id, true);
            }
        } else {
            press(&mut app, 20, 20);
            moved(&mut app, 45, 45);
            release(&mut app, 45, 45);
            app.key(&named(Key::Escape));
            assert_eq!(app.image, original);
            press(&mut app, 20, 20);
            moved(&mut app, 45, 45);
            release(&mut app, 45, 45);
            app.key(&named(Key::Enter));
            assert_eq!(app.image.pixel(45, 45), RED);
        }
        assert_eq!(app.image.pixel(20, 20), image::TRANSPARENT);
        assert_eq!(app.image.pixel(10, 10), BLUE);
        app.run(Command::Undo);
        assert_eq!(app.image, original);
    }
}

#[test]
fn a_lifted_selection_goes_back_where_it_came_from_hole_and_all() {
    let put_back = |take_it_back: &dyn Fn(&mut App)| {
        let mut app = app();
        app.secondary = BLUE;
        app.image
            .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
            .unwrap();
        app.choose_tool(Tool::Select);
        app.selection = Some(Rect::new(100, 100, 40, 40));
        let before = app.image.clone();
        press(&mut app, 110, 110);
        moved(&mut app, 200, 200);
        release(&mut app, 200, 200);
        assert!(app.floating.is_some());
        assert_ne!(app.image, before);

        take_it_back(&mut app);
        assert!(app.floating.is_none(), "the lifted picture is still up");
        assert_eq!(app.image, before, "the hole it left was not filled back");
        assert_eq!(
            app.selection,
            Some(Rect::new(100, 100, 40, 40)),
            "and what was chosen is chosen again"
        );
    };
    put_back(&|app| app.key(&named(Key::Escape)));
    put_back(&|app| app.run(Command::Undo));
}

#[test]
fn a_whole_move_is_one_step_of_the_history_rather_than_two() {
    let mut app = app();
    app.secondary = BLUE;
    app.image
        .fill(Rect::new(100, 100, 40, 40), RED, image::Paint::Replace)
        .unwrap();
    app.choose_tool(Tool::Select);
    app.selection = Some(Rect::new(100, 100, 40, 40));
    let before = app.image.clone();

    press(&mut app, 110, 110);
    moved(&mut app, 210, 210);
    release(&mut app, 210, 210);
    app.key(&named(Key::Enter));
    assert!(app.floating.is_none());
    assert_eq!(app.image.pixel(205, 205), RED, "it did not land");
    assert_eq!(app.image.pixel(105, 105), BLUE, "it left no hole behind");

    // One undo takes the whole move back. Two steps would put back a
    // picture with a hole in it and nothing to fill it — a picture nobody
    // ever saw.
    app.run(Command::Undo);
    assert_eq!(app.image, before, "one undo did not take the move back");
}

#[test]
fn the_wheel_zooms_on_its_own_and_the_held_wheel_pushes_the_picture_about() {
    let mut app = app();
    let over = middle(&app);
    event_at(&mut app, over, &motion());
    let started_at = app.placement().zoom();

    let held = app.placement().image_point(over.0, over.1);
    event_at(&mut app, over, &wheel(0, -1));
    let larger = app.placement().zoom();
    assert!(
        (larger - started_at * zoom_pan::STEP).abs() < 1.0e-9,
        "{started_at} did not grow a step to {larger}"
    );
    let now = app.placement().window_point(held.0, held.1);
    assert!((now.0 - over.0).abs() < 1.0e-6, "{over:?} {now:?}");
    assert_eq!(app.status.text(), "Showing at 120%");
    event_at(&mut app, over, &wheel(0, 1));
    assert!(
        (app.placement().zoom() - started_at).abs() < 1.0e-9,
        "and back"
    );

    let tools = app.layout().tools[0].1;
    let elsewhere = (f64::from(tools.x) + 2.0, f64::from(tools.y) + 2.0);
    event_at(&mut app, elsewhere, &wheel(0, -1));
    assert!((app.placement().zoom() - started_at).abs() < 1.0e-9);

    // Middle-drag pans regardless of tool/pointer when the image exceeds the window; ZoomFit
    // before ZoomActual centers it so it can pan in every direction.
    app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
    app.run(Command::ZoomFit);
    app.run(Command::ZoomActual);
    app.choose_tool(Tool::Brush);
    let before = app.image.clone();
    let pan = app.placement().origin();
    let grip = middle(&app);
    event_at(&mut app, grip, &button_down(BTN_MIDDLE));
    assert!(app.view.is_held());
    let to = (grip.0 + 40.0, grip.1 + 25.0);
    event_at(&mut app, to, &motion());
    assert_eq!(app.view.cursor(), Some(CursorShape::Grabbing));
    event_at(&mut app, to, &button_up(BTN_MIDDLE));
    assert!(!app.view.is_held());
    assert_eq!(app.view.cursor(), None);
    let moved_to = app.placement().origin();
    assert!(
        (moved_to.0 - pan.0 - 40.0).abs() < 1.0e-6,
        "{pan:?} {moved_to:?}"
    );
    assert!(
        (moved_to.1 - pan.1 - 25.0).abs() < 1.0e-6,
        "{pan:?} {moved_to:?}"
    );
    assert_eq!(app.image, before, "pushing the picture about drew on it");

    event_at(&mut app, to, &wheel(1, 0));
    let tilted = app.placement().origin();
    assert!(
        (tilted.0 - moved_to.0 + zoom_pan::WHEEL_PAN).abs() < 1.0e-6,
        "{moved_to:?} {tilted:?}"
    );
    assert_eq!(app.placement().zoom(), 1.0, "and does not zoom");
}

#[test]
fn two_fingers_push_the_picture_about_and_zoom_it_with_control_held() {
    let mut app = app();
    app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
    app.run(Command::ZoomActual);
    let over = middle(&app);
    let before = app.placement().origin();
    event_at(&mut app, over, &fingers(-30.0, 20.0));
    let after = app.placement().origin();
    assert!(
        (after.0 - before.0 - 30.0).abs() < 1.0e-6 && (after.1 - before.1 + 20.0).abs() < 1.0e-6,
        "{before:?} {after:?}"
    );
    assert_eq!(app.placement().zoom(), 1.0, "two fingers alone never zoom");

    let held = app.placement().image_point(over.0, over.1);
    app.pointer_event(
        over,
        &fingers(0.0, -zoom_pan::TOUCHPAD_NOTCH),
        with_control(),
    );
    assert!((app.placement().zoom() - zoom_pan::STEP).abs() < 1.0e-9);
    let now = app.placement().window_point(held.0, held.1);
    assert!(
        (now.0 - over.0).abs() < 1.0e-6 && (now.1 - over.1).abs() < 1.0e-6,
        "{over:?} {now:?}"
    );
}

#[test]
fn a_pinch_zooms_about_where_the_fingers_came_down() {
    let mut app = app();
    app.image = Image::new(4_000, 3_000, image::WHITE).expect("a large picture");
    app.run(Command::ZoomActual);
    let area = app.layout().canvas;
    let at = (f64::from(area.x) + 200.0, f64::from(area.y) + 150.0);
    let held = app.placement().image_point(at.0, at.1);
    app.pinch(&Pinch::Began { at });
    app.pinch(&Pinch::Moved {
        scale: 2.0,
        moved: (0.0, 0.0),
    });
    app.pinch(&Pinch::Ended { cancelled: false });
    let placement = app.placement();
    assert_eq!(placement.zoom(), 2.0);
    let now = placement.window_point(held.0, held.1);
    assert!(
        (now.0 - at.0).abs() < 1.0e-6 && (now.1 - at.1).abs() < 1.0e-6,
        "{at:?} {now:?}"
    );
    assert_eq!(app.status.text(), "Showing at 200%");

    app.pinch(&Pinch::Began { at });
    app.pinch(&Pinch::Moved {
        scale: 0.5,
        moved: (0.0, 0.0),
    });
    app.pinch(&Pinch::Ended { cancelled: true });
    assert_eq!(app.placement().zoom(), 2.0);
}

#[test]
fn the_fill_tolerance_is_chosen_beside_the_tools_and_is_what_a_fill_uses() {
    let mut window = app();
    assert!(window.layout().tolerances.is_empty());
    window.choose_tool(Tool::Fill);
    let offered: Vec<u32> = window
        .layout()
        .tolerances
        .iter()
        .map(|(tolerance, _)| *tolerance)
        .collect();
    assert_eq!(offered, crate::tool::TOLERANCES.to_vec());
    let (wide, button) = *window
        .layout()
        .tolerances
        .last()
        .expect("the widest tolerance has a button");
    click_at(
        &mut window,
        (f64::from(button.x) + 2.0, f64::from(button.y) + 2.0),
    );
    assert_eq!(window.settings.tolerance, wide);
    assert!(window.status.text().contains('%'));

    let nearly = 0xfff4_f4f4;
    let try_fill = |tolerance: u32| {
        let mut app = app();
        app.settings.tolerance = tolerance;
        app.settings.colour = RED;
        app.image.set(200, 200, nearly);
        app.choose_tool(Tool::Fill);
        click(&mut app, 100, 100);
        app.image.pixel(200, 200)
    };
    assert_eq!(try_fill(wide), RED, "a wide tolerance crossed it");
    assert_ne!(try_fill(0), RED, "and none at all did not");
}
type RegionRequests = HeldWork<RegionJob, Result<RegionReply, crate::messages::Notice>>;
fn held_regions(app: &mut App) -> RegionRequests {
    hold_work(&mut app.region_work)
}
#[track_caller]
fn finish_region(requests: &RegionRequests, app: &mut App) -> RegionJob {
    let mut pending = requests.borrow_mut();
    assert!(!pending.is_empty(), "admitted region");
    let (job, send) = pending.remove(0);
    drop(pending);
    send.send(work_region(job.clone())).ok().unwrap();
    app.tick(0);
    job
}

#[test]
fn a_pending_fill_leaves_input_live_and_rejects_a_newer_edit() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 100, 100);
    assert!(app.region_busy(Tool::Fill));
    assert!(!app.can_undo());
    assert_eq!(app.image.pixel(100, 100), image::WHITE);
    app.run(Command::ZoomIn);
    assert!(app.placement().zoom() > 1.0);
    app.choose_tool(Tool::Brush);
    app.image.set(0, 0, BLUE);
    app.touched();
    finish_region(&requests, &mut app);
    assert_eq!(app.image.pixel(0, 0), BLUE);
    assert_eq!(app.image.pixel(100, 100), image::WHITE);
    assert!(!app.can_undo());
}

#[test]
fn no_op_fills_admit_no_worker_and_change_no_history_or_dirty_state() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.tolerance = 0;
    for colour in [image::WHITE, image::TRANSPARENT] {
        app.settings.colour = colour;
        click(&mut app, 100, 100);
        assert!(requests.borrow().is_empty());
        assert!(!app.has_unsaved_work());
        assert!(!app.can_undo());
    }
}

#[test]
fn one_completed_fill_has_one_undo_and_a_new_document_retires_the_next() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    let before = app.image.clone();
    click(&mut app, 100, 100);
    finish_region(&requests, &mut app);
    assert_eq!(app.image.pixel(0, 0), RED);
    app.run(Command::Undo);
    assert_eq!(app.image, before);
    assert!(!app.can_undo());
    click(&mut app, 100, 100);
    app.new_picture();
    let new = app.image.clone();
    finish_region(&requests, &mut app);
    assert_eq!(app.image, new);
}

#[test]
fn a_gradient_reuses_its_area_keeps_only_the_latest_endpoint_and_has_one_undo() {
    let mut app = app();
    app.image = Image::new(30, 20, image::WHITE).unwrap();
    app.run(Command::ZoomFit);
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    app.secondary = BLUE;
    let before = app.image.clone();
    let start = at(&app, 1, 1);
    app.begin_picture_drag(start.0, start.1, false);
    for x in [5, 10, 15] {
        let end = at(&app, x, 1);
        app.continue_drag(end.0, end.1);
    }
    let end = at(&app, 25, 1);
    app.finish_drag(end.0, end.1);
    assert_eq!(requests.borrow().len(), 1, "only one admitted worker");
    let first = finish_region(&requests, &mut app);
    assert_eq!(app.image, before, "the superseded preview never lands");
    assert_eq!(
        requests.borrow().len(),
        1,
        "only the newest waiting endpoint survives"
    );
    let cached = first.area.lock().unwrap().as_ref().unwrap().clone();
    let last = finish_region(&requests, &mut app);
    assert!(matches!(
        last.operation,
        RegionOperation::Gradient { finished: true, .. }
    ));
    assert!(Arc::ptr_eq(
        &cached,
        last.area.lock().unwrap().as_ref().unwrap()
    ));
    assert_ne!(app.image, before);
    assert!(
        app.region_area.lock().unwrap().is_none(),
        "transient area freed after completion"
    );
    app.run(Command::Undo);
    assert_eq!(app.image, before);
    assert!(!app.can_undo());
}

#[test]
fn translucent_gradient_previews_and_release_apply_once_to_the_original_picture() {
    let mut app = app();
    app.image = Image::new(8, 3, 0x8030_4050).unwrap();
    app.run(Command::ZoomFit);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = 0x40ff_0000;
    app.secondary = 0x8000_ff00;
    let base = app.image.clone();
    let requests = held_regions(&mut app);
    let from = at(&app, 0, 1);
    let first = at(&app, 3, 1);
    let last = at(&app, 7, 1);
    app.begin_picture_drag(from.0, from.1, false);
    finish_region(&requests, &mut app);
    app.continue_drag(first.0, first.1);
    finish_region(&requests, &mut app);
    let preview = app.image.clone();
    assert!(preview != base);
    app.continue_drag(last.0, last.1);
    finish_region(&requests, &mut app);
    app.finish_drag(last.0, last.1);
    let job = finish_region(&requests, &mut app);
    let RegionOperation::Gradient {
        from,
        to,
        colours,
        tolerance,
        finished,
    } = job.operation
    else {
        panic!("final gradient");
    };
    assert!(finished);
    let area = base
        .flood_area(from.0.floor() as i32, from.1.floor() as i32, tolerance)
        .unwrap();
    let mut expected = base.clone();
    expected.gradient(&area, from, to, colours.0, colours.1);
    assert!(
        app.image == expected,
        "previews never accumulate alpha or colour on one another"
    );
    assert_eq!(app.history.bytes(), base.bytes());
    app.run(Command::Undo);
    assert!(app.image == base);
}

#[test]
fn shape_discovery_remembers_motion_and_release_before_the_area_arrives() {
    let mut app = app();
    app.image = Image::new(30, 20, image::WHITE).unwrap();
    app.image
        .fill(Rect::new(2, 2, 6, 6), RED, image::Paint::Replace)
        .unwrap();
    app.run(Command::ZoomFit);
    app.choose_tool(Tool::Select);
    app.settings.selecting = Selecting::Shape;
    let requests = held_regions(&mut app);
    let from = at(&app, 3, 3);
    let to = at(&app, 15, 12);
    app.begin_picture_drag(from.0, from.1, false);
    app.continue_drag(to.0, to.1);
    app.finish_drag(to.0, to.1);
    finish_region(&requests, &mut app);
    assert!(app.drag.is_none());
    let floating = app.floating.as_ref().unwrap();
    assert_eq!((floating.x, floating.y), (14, 11));
    app.settle_floating().expect("it lands");
    assert!(app.chosen_shape().is_some());
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(3, 3), RED);
}

#[test]
fn a_failed_or_disconnected_fill_keeps_the_picture_and_history() {
    for disconnect in [false, true] {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        let before = app.image.clone();
        click(&mut app, 100, 100);
        let (_, send) = requests.borrow_mut().remove(0);
        if disconnect {
            drop(send);
        } else {
            send.send(Err("no room for the fill".into())).ok().unwrap();
        }
        app.tick(0);
        assert_eq!(app.image, before);
        assert!(!app.can_undo());
        assert!(!app.has_unsaved_work());
        assert!(app.status.is_trouble());
    }
}

#[test]
fn save_on_the_way_to_close_waits_for_the_requested_fill() {
    let scratch = Directory::new("paint-pending-fill-save");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let requests = held_regions(&mut app);
    app.document.opened(&path);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 100, 100);
    app.request_close();
    let step = app.document.answer(document::Unsaved::Save);
    app.carry_out(step);
    assert!(app.effects.is_empty());
    assert!(!path.exists());
    finish_region(&requests, &mut app);
    assert_eq!(formats::read(&path).unwrap().pixel(0, 0), RED);
    assert_eq!(app.effects, [Effect::Exit]);
}

#[test]
fn escape_cancels_a_pending_gradient_and_late_success_cannot_land() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    let before = app.image.clone();
    let start = at(&app, 100, 100);
    app.begin_picture_drag(start.0, start.1, false);
    assert!(app.run_window_command(WindowCommand::Cancel.id()));
    finish_region(&requests, &mut app);
    assert_eq!(app.image, before);
    assert!(!app.has_unsaved_work());
    assert!(!app.can_undo());
}

#[test]
fn replacement_questions_keep_a_pending_fill_until_an_actual_replacement() {
    for action in [Command::New, Command::Open, Command::Paste] {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        if action == Command::Paste {
            app.open_path(Path::new("next.png"));
        } else {
            app.run(action);
        }
        assert!(
            app.document.standing(),
            "a pending edit asks before replacement"
        );
        assert!(app.has_unsaved_work());
        let step = app.document.answer(document::Unsaved::Cancel);
        app.carry_out(step);
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(0, 0), RED);
        assert!(app.can_undo());
    }
}
#[test]
fn a_released_fill_survives_a_tool_switch_and_a_nonediting_press() {
    for tool in [Tool::Select, Tool::Picker] {
        let mut app = app();
        let requests = held_regions(&mut app);
        app.choose_tool(Tool::Fill);
        app.settings.colour = RED;
        click(&mut app, 100, 100);
        app.choose_tool(tool);
        click(&mut app, 200, 200);
        finish_region(&requests, &mut app);
        assert_eq!(app.image.pixel(0, 0), RED);
        assert!(app.has_unsaved_work());
    }
}
#[test]
fn a_shape_selection_press_waits_for_the_released_fill_without_cancelling_it() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 100, 100);
    app.choose_tool(Tool::Select);
    app.settings.selecting = Selecting::Shape;
    click(&mut app, 200, 200);
    assert_eq!(requests.borrow().len(), 1, "the fill retains its worker");
    finish_region(&requests, &mut app);
    assert_eq!(app.image.pixel(0, 0), RED);
    finish_region(&requests, &mut app);
    assert!(app.chosen_shape().is_some());
    assert!(app.drag.is_none());
    assert_eq!(app.history.retained().count(), 1);
}

#[test]
fn a_finished_gradient_survives_a_tool_switch() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    let start = at(&app, 100, 100);
    let end = at(&app, 200, 100);
    app.begin_picture_drag(start.0, start.1, false);
    app.finish_drag(end.0, end.1);
    app.choose_tool(Tool::Picker);
    finish_region(&requests, &mut app);
    finish_region(&requests, &mut app);
    assert_ne!(app.image.pixel(100, 100), image::WHITE);
    assert!(app.can_undo());
}
#[test]
fn a_stale_gradient_preview_restores_the_original_base() {
    let mut app = app();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    let base = app.image.clone();
    let start = at(&app, 100, 100);
    app.begin_picture_drag(start.0, start.1, false);
    finish_region(&requests, &mut app);
    assert!(app.image != base);
    let end = at(&app, 200, 100);
    app.continue_drag(end.0, end.1);
    app.document.changed(Instant::now());
    finish_region(&requests, &mut app);
    assert!(app.image == base);
    assert!(app.drag.is_none());
}
#[test]
fn cancelling_region_work_runs_its_deferred_save_on_the_committed_picture() {
    let scratch = Directory::new("paint-cancelled-fill-save");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let requests = held_regions(&mut app);
    let base = app.image.clone();
    app.document.opened(&path);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 100, 100);
    app.run(Command::Save);
    assert!(!path.exists());
    app.run(Command::Undo);
    assert!(formats::read(&path).unwrap() == base);
    finish_region(&requests, &mut app);
    assert!(app.image == base);
}

fn hold_reads(app: &mut App) -> HeldWork<ReadJob, Result<ReadReply, String>> {
    let requests: HeldWork<ReadJob, Result<ReadReply, String>> = Default::default();
    let captured = requests.clone();
    app.reads.executor = Box::new(move |job| {
        let (send, receive) = std::sync::mpsc::channel();
        captured.borrow_mut().push((job, send));
        seeddesk_app_storage::saved::ReadTask::from_receiver(receive)
    });
    requests
}

fn read_reply(
    job: ReadJob,
    result: Result<Image, crate::messages::Notice>,
) -> Result<ReadReply, String> {
    Ok(ReadReply {
        path: job.path,
        receipt: job.receipt,
        missing: false,
        result,
        signature: None,
    })
}

#[test]
fn a_withheld_open_keeps_input_live_and_a_later_edit_rejects_its_result() {
    let mut app = app();
    let requests = hold_reads(&mut app);
    let before = app.image.clone();
    app.open_file_now(Path::new("first.png"));
    assert!(app.picture_io_pending());
    app.run(Command::ZoomIn);
    app.image.set(0, 0, 0xff12_3456);
    app.document.changed(Instant::now());
    let (job, send) = requests.borrow_mut().remove(0);
    send.send(read_reply(job, Ok(Image::new(2, 2, image::WHITE).unwrap())))
        .unwrap();
    app.tick(0);
    assert_eq!(
        (app.image.width(), app.image.height()),
        (before.width(), before.height())
    );
    assert_eq!(app.image.pixel(0, 0), 0xff12_3456);
    assert!(app.document.path().is_none());
}

#[test]
fn a_new_document_and_newer_open_each_retire_an_older_open() {
    let mut app = app();
    let requests = hold_reads(&mut app);
    app.open_file_now(Path::new("old.png"));
    assert!(app.opening());
    app.run(Command::New);
    assert!(!app.opening());
    let (job, send) = requests.borrow_mut().remove(0);
    assert!(send
        .send(read_reply(job, Err("old failure".into())))
        .is_err());
    app.tick(0);
    assert!(!app.status.text().contains("old failure"));
    app.open_file_now(Path::new("first.png"));
    app.open_file_now(Path::new("newest.png"));
    assert_eq!(
        requests.borrow().len(),
        2,
        "the newer read starts while the older one is withheld"
    );
    let (job, send) = requests.borrow_mut().remove(1);
    send.send(read_reply(job, Ok(Image::new(3, 4, image::WHITE).unwrap())))
        .unwrap();
    app.tick(0);
    assert_eq!((app.image.width(), app.image.height()), (3, 4));
    assert_eq!(app.document.path(), Some(Path::new("newest.png")));
    assert!(
        !app.opening(),
        "a superseded read does not keep the current opening busy"
    );
    let (job, send) = requests.borrow_mut().remove(0);
    assert!(send
        .send(read_reply(job, Ok(Image::new(2, 2, BLUE).unwrap())))
        .is_err());
    app.tick(0);
    assert_eq!((app.image.width(), app.image.height()), (3, 4));
}

#[test]
fn a_ready_orphan_scan_waits_for_the_withheld_launch_read_before_offering_recovery() {
    let mut crashed = app();
    crashed.image.set(0, 0, RED);
    crashed.document.changed(Instant::now());
    crashed.keep_copy_if_due(Instant::now() + std::time::Duration::from_secs(60));
    crashed.document.flush();
    crashed.document.finish_recovery_for_test();
    drop(crashed);
    let mut app = app();
    let requests = hold_reads(&mut app);
    app.open_path(Path::new("launch.png"));
    app.look_for_unsaved_work();
    app.document.finish_recovery_scan_for_test();
    app.tick(0);
    app.document.finish_recovery_load_for_test();
    app.tick(0);
    assert!(app.opening());
    assert!(
        asked(&app).is_none(),
        "launch pathname is still being decided"
    );
    let (job, send) = requests.borrow_mut().remove(0);
    send.send(read_reply(job, Ok(Image::new(2, 2, BLUE).unwrap())))
        .unwrap();
    app.tick(0);
    assert_eq!(app.document.path(), Some(Path::new("launch.png")));
    assert!(
        asked(&app).is_none(),
        "opening a named picture does not offer an unrelated orphan"
    );
    assert_eq!(app.image.pixel(0, 0), BLUE);
}

#[test]
fn a_save_as_answer_is_written_while_the_launch_read_is_withheld() {
    let scratch = Directory::new("paint-save-as-during-launch");
    let path = scratch.path.join("kept.png");
    let mut app = app();
    let (_asked, _explorer) = file_explorer();
    let reads = app.withhold_reads_for_test();
    let before = app.image.clone();
    app.open_path(Path::new("launch.png"));
    app.look_for_unsaved_work();
    app.run(Command::SaveAs);
    answer(&mut app, chose(&path));
    assert!(app.opening(), "the launch read has not answered");
    assert!(formats::read(&path).unwrap() == before);
    assert_eq!(reads.borrow().len(), 1);
    reads.borrow_mut().remove(0)(Image::new(2, 2, BLUE).unwrap());
    app.tick(0);
    assert_eq!(app.image.pixel(0, 0), BLUE);
}

#[test]
fn withheld_resize_keeps_input_live_and_fences_edits_new_documents_and_failures() {
    let mut app = app();
    let requests = hold_work(&mut app.image_work);
    let before = app.image.clone();
    app.resize_to(8193, 1);
    assert!(app.resizing_picture());
    assert_eq!(app.image, before);
    app.run(Command::ZoomIn);
    app.image.set(0, 0, RED);
    app.touched();
    let (_, send) = requests.borrow_mut().remove(0);
    send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
    app.tick(0);
    assert_eq!(app.image.width(), before.width());
    assert_eq!(app.image.pixel(0, 0), RED);
    app.resize_to(8193, 1);
    app.resize_to(8194, 1);
    app.resize_to(8195, 1);
    assert_eq!(requests.borrow().len(), 1);
    let (_, send) = requests.borrow_mut().remove(0);
    send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
    app.tick(0);
    assert_eq!(
        match requests.borrow()[0].0.operation {
            ImageOperation::Resize(w, h) => (w, h),
            _ => unreachable!(),
        },
        (8195, 1)
    );
    let (_, send) = requests.borrow_mut().remove(0);
    send.send(Err(
        "there is not enough memory to resize this picture".into()
    ))
    .unwrap();
    app.tick(0);
    assert_eq!(app.image.pixel(0, 0), RED);
    assert!(app.status.is_trouble());
    app.resize_to(8193, 1);
    app.new_picture();
    let current = app.image.clone();
    let (_, send) = requests.borrow_mut().remove(0);
    send.send(Ok(Image::new(8193, 1, BLUE).unwrap())).unwrap();
    app.tick(0);
    assert_eq!(app.image, current);
}

#[test]
fn a_completed_background_resize_records_exactly_one_history_step() {
    let mut app = app();
    let before = app.image.clone();
    app.resize_to(8193, 1);
    assert_eq!(app.image.width(), 8193);
    assert!(app.has_unsaved_work());
    app.run(Command::Undo);
    assert_eq!(app.image, before);
    assert!(!app.can_undo());
}
#[test]
fn released_resampling_lands_or_saves_its_result_and_survives_moving() {
    for action in 0..4 {
        let directory = Directory::new(&format!("released-scale-{action}"));
        let path = directory.path.join("scaled.png");
        let mut app = app();
        app.image = Image::new(20, 20, image::WHITE).unwrap();
        app.document.opened(&path);
        let original = Image::from_argb(2, 2, vec![RED, BLUE, 0x8000_ff00, image::WHITE]).unwrap();
        app.floating = Some(plain_floating(original.clone(), 3, 4));
        let requests = hold_work(&mut app.image_work);
        let area = Rect::new(3, 4, 7, 5);
        app.scale_floating(&original, Rect::new(3, 4, 2, 2), area, true);
        match action {
            0 => {
                app.run_window_command(WindowCommand::Accept.id());
            }
            1 => {
                // This click only lands and samples. Brush click-away replay
                // has its own exact-pixel and two-step history test below.
                app.choose_tool(Tool::Picker);
                let point = at(&app, 18, 18);
                app.begin_picture_drag(point.0, point.1, false);
            }
            2 => {
                app.run(Command::Save);
            }
            _ => {
                app.drag = Some(Drag::Move {
                    grab: (0, 0),
                    lift: None,
                    carried: false,
                });
                let point = at(&app, 8, 9);
                app.continue_drag(point.0, point.1);
                app.finish_drag(point.0, point.1);
                app.settle_floating()
                    .expect("the landing waits for the scale");
            }
        }
        assert!(app.floating.is_some());
        assert!(!app.can_undo());
        let (job, send) = requests.borrow_mut().remove(0);
        assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
        send.send(work_image(job)).unwrap();
        app.tick(0);
        let resized = original.resampled_until(7, 5, || false).unwrap();
        let mut expected = Image::new(20, 20, image::WHITE).unwrap();
        let (x, y) = if action == 3 { (8, 9) } else { (3, 4) };
        expected.stamp(&resized, x, y).unwrap();
        assert!(
            app.image == expected,
            "released resampling is the image that lands"
        );
        assert!(app.floating.is_none());
        if action == 2 {
            assert!(formats::read(&path).unwrap() == expected);
        }
        assert_eq!(
            app.history.bytes(),
            7 * 5 * 4,
            "only what it landed on is kept"
        );
        app.run(Command::Undo);
        assert_eq!(app.image.pixel(x, y), image::WHITE);
        assert!(!app.can_undo());
    }
}
type HeldImages = HeldWork<ImageJob, Result<Image, crate::messages::Notice>>;
fn withheld_scaled_paste(path: &Path) -> (App, Image, Image, HeldImages) {
    let mut app = app();
    app.image = Image::new(20, 20, image::WHITE).unwrap();
    for y in 0..20 {
        for x in 0..20 {
            app.image.set(
                x,
                y,
                0xff00_0000 | ((x as u32 * 10) << 16) | ((y as u32 * 10) << 8),
            );
        }
    }
    let base = app.image.clone();
    app.document.opened(path);
    let piece = Image::from_argb(
        2,
        2,
        vec![image::TRANSPARENT, 0x80ff_0000, BLUE, 0x80ff_ffff],
    )
    .unwrap();
    app.floating = Some(plain_floating(piece.clone(), 3, 4));
    app.tool = Tool::Select;
    let requests = hold_work(&mut app.image_work);
    app.scale_floating(&piece, Rect::new(3, 4, 2, 2), Rect::new(3, 4, 7, 5), true);
    (app, base, piece, requests)
}
fn finish_scaled_paste(app: &mut App, requests: &HeldImages) {
    let (job, send) = requests.borrow_mut().remove(0);
    assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
    send.send(work_image(job)).unwrap();
    app.tick(0);
}
#[test]
fn a_queued_paste_survives_scale_undo_failure_or_a_stale_reply() {
    for why in ["undo", "failure", "stale"] {
        let (mut app, base, _, requests) = withheld_scaled_paste(Path::new("saved.png"));
        let paste = Image::new(2, 3, BLUE).unwrap();
        app.run(Command::Paste);
        app.pasted_image(&formats::encode(&paste).unwrap());
        if why == "undo" {
            app.run(Command::Undo);
            assert!(app.image == base);
        } else if why == "stale" {
            app.document.changed(Instant::now());
        }
        let (job, send) = requests.borrow_mut().remove(0);
        send.send(if why == "failure" {
            Err("not enough memory".into())
        } else {
            work_image(job)
        })
        .unwrap();
        app.tick(0);
        assert!(
            app.floating.as_ref().unwrap().image == paste,
            "the queued paste stays reachable after {why}"
        );
        assert!(app.floating_scale.is_none());
    }
}

#[test]
fn a_pending_scale_flip_keeps_exact_transparency_and_the_picture_beneath() {
    let (mut app, base, piece, requests) = withheld_scaled_paste(Path::new("saved.png"));
    app.run(Command::FlipAcross);
    finish_scaled_paste(&mut app, &requests);
    let flipped = piece
        .resampled_until(7, 5, || false)
        .unwrap()
        .flipped(Flip::Across)
        .unwrap();
    assert!(app.floating.as_ref().unwrap().image == flipped);
    assert!(
        app.image == base,
        "Flip leaves the varied picture underneath unchanged"
    );
    assert_eq!(app.history.retained().count(), 0);
    app.run(Command::Undo);
    assert!(app.floating.is_none());
    assert!(app.image == base);
    assert!(!app.can_undo());
}
#[test]
fn a_pending_scale_save_then_paste_writes_only_the_scaled_piece() {
    let directory = Directory::new("paint-scale-save-then-paste");
    let path = directory.path.join("kept.png");
    let (mut app, mut base, piece, requests) = withheld_scaled_paste(&path);
    let unscaled = base.clone();
    let paste = Image::new(2, 3, BLUE).unwrap();
    app.run(Command::Save);
    app.pasted_image(&formats::encode(&paste).unwrap());
    finish_scaled_paste(&mut app, &requests);
    base.stamp(&piece.resampled_until(7, 5, || false).unwrap(), 3, 4)
        .unwrap();
    assert!(formats::read(&path).unwrap() == base);
    assert!(app.image == base);
    assert!(app.floating.as_ref().unwrap().image == paste);
    assert_eq!(
        app.history.retained().count(),
        2,
        "the scaled landing and the later floating paste are separate steps"
    );
    assert!(
        app.document.unsaved(),
        "the later floating paste still needs saving"
    );
    app.run(Command::Undo);
    assert!(app.floating.is_none());
    assert!(app.image == base, "the saved scaled piece stays put");
    app.run(Command::Undo);
    assert!(app.image == unscaled);
    app.run(Command::Redo);
    assert!(app.image == base && app.floating.is_none());
    app.run(Command::Redo);
    assert!(app.image == base);
    assert!(app.floating.as_ref().unwrap().image == paste);
}
#[test]
fn a_pending_scale_paste_then_copy_lands_and_copies_the_new_paste() {
    let (mut app, mut base, piece, requests) = withheld_scaled_paste(Path::new("saved.png"));
    let paste = Image::new(2, 3, BLUE).unwrap();
    app.pasted_image(&formats::encode(&paste).unwrap());
    app.run(Command::Copy);
    finish_scaled_paste(&mut app, &requests);
    base.stamp(&piece.resampled_until(7, 5, || false).unwrap(), 3, 4)
        .unwrap();
    base.stamp(&paste, 3, 4).unwrap();
    assert!(app.image == base);
    assert!(app.floating.is_none());
    assert!(offered(&app) == paste);
    assert_eq!(app.history.retained().count(), 2);
}

#[test]
fn released_scaling_lands_before_paste_copy_cut_flip_or_a_brush_click() {
    for action in 0..5 {
        let mut app = app();
        app.image = Image::new(20, 20, image::WHITE).unwrap();
        app.document.opened(Path::new("saved.png"));
        let mut original = Image::new(2, 2, RED).unwrap();
        original.set(1, 1, BLUE);
        app.floating = Some(plain_floating(original.clone(), 3, 4));
        app.selection = Some(Rect::new(3, 4, 2, 2));
        let requests = hold_work(&mut app.image_work);
        app.scale_floating(
            &original,
            Rect::new(3, 4, 2, 2),
            Rect::new(3, 4, 7, 5),
            true,
        );
        let paste = Image::new(2, 3, BLUE).unwrap();
        match action {
            0 => app.pasted_image(&formats::encode(&paste).unwrap()),
            1 => app.run(Command::Copy),
            2 => app.run(Command::Cut),
            3 => app.run(Command::FlipAcross),
            _ => {
                app.choose_tool(Tool::Brush);
                app.settings.size = 1;
                app.settings.colour = 0x8000_00ff;
                let point = at(&app, 17, 17);
                app.begin_picture_drag(point.0, point.1, false);
                app.finish_drag(point.0, point.1);
            }
        }
        let (job, send) = requests.borrow_mut().remove(0);
        assert!(!job.cancel.load(std::sync::atomic::Ordering::Relaxed));
        send.send(work_image(job)).unwrap();
        app.tick(0);
        let resized = original.resampled_until(7, 5, || false).unwrap();
        let mut landed = Image::new(20, 20, image::WHITE).unwrap();
        landed.stamp(&resized, 3, 4).unwrap();
        match action {
            0 => {
                assert!(app.image == landed);
                assert!(app.floating.as_ref().unwrap().image == paste);
                assert_eq!(
                    app.history.retained().count(),
                    2,
                    "the scaled landing and the later floating paste are separate steps"
                );
                app.run(Command::Undo);
                assert!(app.floating.is_none());
                assert!(app.image == landed);
                app.run(Command::Undo);
                assert_eq!(app.image.pixel(3, 4), image::WHITE);
                app.run(Command::Redo);
                assert!(app.image == landed && app.floating.is_none());
                app.run(Command::Redo);
                assert!(app.image == landed);
                assert!(app.floating.as_ref().unwrap().image == paste);
            }
            1 | 2 => {
                assert!(offered(&app) == resized);
                assert!(app.floating.is_none());
                if action == 1 {
                    assert!(app.image == landed);
                }
            }
            3 => assert!(
                app.floating.as_ref().unwrap().image == resized.flipped(Flip::Across).unwrap()
            ),
            _ => {
                let mut expected = self::app();
                expected.image = landed.clone();
                expected.choose_tool(Tool::Brush);
                expected.settings.size = 1;
                expected.settings.colour = 0x8000_00ff;
                click(&mut expected, 17, 17);
                assert!(
                    app.image == expected.image,
                    "the deferred click draws one translucent dot"
                );
                assert_eq!(app.history.retained().count(), 2);
                app.run(Command::Undo);
                assert!(app.image == landed);
            }
        }
    }
}
#[test]
fn pasting_during_a_withheld_gradient_restores_the_base_before_floating_and_undo() {
    let mut app = app();
    app.image = Image::new(30, 20, image::WHITE).unwrap();
    app.document.opened(Path::new("saved.png"));
    let base = app.image.clone();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    let start = at(&app, 4, 4);
    app.begin_picture_drag(start.0, start.1, false);
    finish_region(&requests, &mut app);
    assert!(app.image != base);
    let end = at(&app, 20, 4);
    app.continue_drag(end.0, end.1);
    app.pasted_image(&formats::encode(&Image::new(2, 2, BLUE).unwrap()).unwrap());
    assert!(app.image == base);
    assert!(app.floating.is_some());
    finish_region(&requests, &mut app);
    assert!(app.image == base);
    app.run(Command::Undo);
    assert!(app.image == base);
    assert!(app.floating.is_none());
}
#[test]
fn accepted_fill_and_gradient_land_before_a_later_paste_and_keep_save_order() {
    for tool in [Tool::Fill, Tool::Gradient] {
        for save in [false, true] {
            let directory = Directory::new("paint-region-paste");
            let path = directory.path.join("kept.png");
            let mut app = app();
            app.image = Image::new(30, 20, image::WHITE).unwrap();
            app.document.opened(&path);
            let base = app.image.clone();
            let requests = held_regions(&mut app);
            app.choose_tool(tool);
            app.settings.colour = RED;
            if tool == Tool::Fill {
                click(&mut app, 4, 4);
            } else {
                let start = at(&app, 4, 4);
                let end = at(&app, 20, 4);
                app.begin_picture_drag(start.0, start.1, false);
                app.finish_drag(end.0, end.1);
            }
            assert!(app.region_accepted);
            if save {
                app.run(Command::Save);
            }
            let paste = Image::new(2, 3, BLUE).unwrap();
            app.pasted_image(&formats::encode(&paste).unwrap());
            assert!(
                app.floating.is_none(),
                "the accepted region result comes first"
            );
            finish_region(&requests, &mut app);
            if tool == Tool::Gradient {
                finish_region(&requests, &mut app);
            }
            let committed = app.image.clone();
            assert!(committed != base);
            assert_eq!(
                app.history.retained().count(),
                2,
                "the accepted region and the later floating paste are separate steps"
            );
            assert!(app.floating.as_ref().unwrap().image == paste);
            if save {
                assert!(formats::read(&path).unwrap() == committed);
                assert!(app.document.unsaved());
            }
            app.run(Command::Undo);
            assert!(app.floating.is_none());
            assert!(app.image == committed);
            app.run(Command::Undo);
            assert!(app.image == base);
            app.run(Command::Redo);
            assert!(app.image == committed && app.floating.is_none());
            app.run(Command::Redo);
            assert!(app.image == committed);
            assert!(app.floating.as_ref().unwrap().image == paste);
        }
    }
}

#[test]
fn a_resize_reply_during_a_gradient_cannot_accept_work_without_a_job_or_spin() {
    for next in ["paste", "fill", "gradient"] {
        let mut app = app();
        app.image = Image::new(30, 20, image::WHITE).unwrap();
        app.document.opened(Path::new("saved.png"));
        let regions = held_regions(&mut app);
        let images = hold_work(&mut app.image_work);
        app.resize_to(31, 20);
        app.choose_tool(Tool::Gradient);
        app.settings.colour = RED;
        let start = at(&app, 4, 4);
        let end = at(&app, 20, 4);
        app.begin_picture_drag(start.0, start.1, false);
        app.continue_drag(end.0, end.1);
        let (job, send) = images.borrow_mut().remove(0);
        send.send(work_image(job)).unwrap();
        app.tick(0);
        let resized = app.image.clone();
        assert_eq!(resized.width(), 31);
        app.finish_drag(end.0, end.1);
        assert!(
            !app.region_accepted,
            "release with no job accepts no region edit"
        );
        if next == "paste" {
            let paste = Image::new(2, 3, BLUE).unwrap();
            app.pasted_image(&formats::encode(&paste).unwrap());
            app.tick(0);
            assert!(app.floating.as_ref().unwrap().image == paste);
            assert!(app.image == resized);
        } else {
            let tool = if next == "fill" {
                Tool::Fill
            } else {
                Tool::Gradient
            };
            app.choose_tool(tool);
            let start = at(&app, 4, 4);
            let end = at(&app, 20, 4);
            app.begin_picture_drag(start.0, start.1, false);
            app.finish_drag(end.0, end.1);
            app.tick(0);
            assert!(app.region_accepted);
            finish_region(&regions, &mut app); // the cancelled older job
            finish_region(&regions, &mut app); // the current edit
            assert!(app.image != resized);
            assert!(!app.region_accepted);
        }
    }
}
#[test]
fn a_region_continuation_requeued_without_work_gets_one_turn_per_poll() {
    let mut app = app();
    app.region_accepted = true;
    app.region_cancel = None;
    app.after_region
        .push_back(AfterRegion::Paste(Image::new(2, 3, BLUE).unwrap()));
    app.poll_region_work();
    assert_eq!(app.after_region.len(), 1);
    assert!(!app.polling_regions);
    app.region_accepted = false;
    app.poll_region_work();
    assert!(app.after_region.is_empty());
    assert_eq!(app.image.pixel(0, 0), BLUE);
}
#[test]
fn a_queued_paste_survives_undo_of_a_withheld_fill() {
    let mut app = app();
    app.document.opened(Path::new("saved.png"));
    let base = app.image.clone();
    let regions = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 4, 4);
    app.run(Command::Paste);
    let paste = Image::new(2, 3, BLUE).unwrap();
    app.pasted_image(&formats::encode(&paste).unwrap());
    app.run(Command::Undo);
    assert!(app.floating.as_ref().unwrap().image == paste);
    assert!(app.image == base);
    finish_region(&regions, &mut app);
    assert!(app.floating.as_ref().unwrap().image == paste);
    assert!(app.image == base);
}

#[test]
fn two_quick_fill_clicks_commit_in_order_as_two_history_steps() {
    let mut app = app();
    app.image = Image::new(10, 4, image::WHITE).unwrap();
    for y in 0..4 {
        app.image.set(5, y, BLUE);
    }
    let base = app.image.clone();
    let requests = held_regions(&mut app);
    app.choose_tool(Tool::Fill);
    app.settings.colour = RED;
    click(&mut app, 2, 2);
    app.settings.colour = 0xff00_ff00;
    click(&mut app, 8, 2);
    assert_eq!(requests.borrow().len(), 1);
    finish_region(&requests, &mut app);
    assert_eq!(app.image.pixel(2, 2), RED);
    assert_eq!(app.image.pixel(8, 2), image::WHITE);
    finish_region(&requests, &mut app);
    assert_eq!(app.image.pixel(8, 2), 0xff00_ff00);
    assert_eq!(app.history.retained().count(), 2);
    app.run(Command::Undo);
    assert_eq!(app.image.pixel(2, 2), RED);
    assert_eq!(app.image.pixel(8, 2), image::WHITE);
    app.run(Command::Undo);
    assert!(app.image == base);
}

#[test]
fn a_click_beyond_one_million_pixels_keeps_the_representable_coordinate() {
    let mut app = app();
    app.image = Image::new(1_000_100, 1, image::WHITE).unwrap();
    app.run(Command::ZoomFit);
    app.choose_tool(Tool::Select);
    let point = at(&app, 1_000_050, 0);
    assert_eq!(app.placement().pixel(point.0, point.1), (1_000_050, 0));
    app.begin_picture_drag(point.0, point.1, false);
    assert!(matches!(
        app.drag,
        Some(Drag::Select {
            start: (1_000_050, 0)
        })
    ));
}
