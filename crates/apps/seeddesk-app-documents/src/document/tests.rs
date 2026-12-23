//! The flow as a window drives it: requests, the steps they answer, and what
//! the window says back.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use seeddesk_ui::TextFieldModifiers;

use super::recovery::QUIET;
use super::{
    title, when_at, Asking, Autosave, Flow, Kind, Recent, Recovered, Recovery, Step, Unsaved,
};
use crate::file_question::{stand_in, Answer, Asked, Question as FileQuestion};
use crate::files::Filter;
use crate::geom::Rect;
use crate::keys::Key;
use crate::owned_work::finish_retirements_for_test;
use crate::test_support::Directory;
use seeddesk_app_services::file_chooser::Purpose;

const WINDOW: Rect = Rect::new(0, 0, 1000, 700);

pub(super) fn kind() -> Kind {
    Kind::new(
        "Paint",
        "picture",
        Filter::named("Pictures", ["png"]),
        "seeddesk-paint",
    )
}

#[track_caller]
fn seed_unsaved(directory: &Directory) -> PathBuf {
    let unsaved = directory.join("state/unsaved");
    let mut slot = super::recovery::Slot::claim(&unsaved).unwrap();
    slot.store(&super::recovery::Description::default(), b"kept payload")
        .unwrap();
    unsaved
}

fn flow_in(directory: &Directory) -> Flow<&'static str> {
    let mut flow = Flow::keeping(
        kind(),
        Recent::at(directory.join("state/recent-files.json")),
        Autosave::in_directory(Some(directory.join("state/unsaved"))),
    );
    flow.lay_out(WINDOW);
    flow
}

fn plain() -> TextFieldModifiers {
    TextFieldModifiers::default()
}

fn key(flow: &mut Flow<&'static str>, key: Key) -> Step<&'static str> {
    flow.key(key, plain(), None).expect("something stands")
}

type Answering = Box<dyn FnOnce(&FileQuestion) -> Answer>;

/// File Explorer, standing in for the real one: it keeps every question this
/// thread asks of it, and answers each with the next answer it was given —
/// or leaves it waiting, as a person still choosing does, when it has none.
struct Explorer {
    asked: Rc<RefCell<Vec<FileQuestion>>>,
    answers: Rc<RefCell<VecDeque<Answering>>>,
    _answering: stand_in::Guard,
}

impl Explorer {
    fn new() -> Self {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let answers = Rc::new(RefCell::new(VecDeque::<Answering>::new()));
        let answering = {
            let asked = Rc::clone(&asked);
            let answers = Rc::clone(&answers);
            stand_in::answering(move |question| {
                asked.borrow_mut().push(question.clone());
                let answer = answers.borrow_mut().pop_front()?;
                Some(answer(question))
            })
        };
        Self {
            asked,
            answers,
            _answering: answering,
        }
    }

    fn will(&self, answer: impl FnOnce(&FileQuestion) -> Answer + 'static) {
        self.answers.borrow_mut().push_back(Box::new(answer));
    }

    fn choosing(&self, path: &Path) {
        let path = path.to_path_buf();
        self.will(move |_| chose(path));
    }

    fn closing(&self) {
        self.will(|_| Answer::Cancelled);
    }

    fn last(&self) -> FileQuestion {
        self.asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked")
    }

    fn times_asked(&self) -> usize {
        self.asked.borrow().len()
    }
}

fn chose(path: PathBuf) -> Answer {
    Answer::Files {
        files: vec![path],
        replace: Vec::new(),
        filter: 0,
    }
}

fn answered(flow: &mut Flow<&'static str>) -> Step<&'static str> {
    let (_, step) = flow.poll().expect("a question stood");
    assert!(!flow.asking(), "the answer was taken");
    step
}

#[test]
fn the_title_marks_unsaved_changes_in_front_of_the_name() {
    assert_eq!(
        title("holiday.png", false, "Paint"),
        "holiday.png \u{2014} Paint"
    );
    assert_eq!(
        title("holiday.png", true, "Paint"),
        "\u{2022} holiday.png \u{2014} Paint"
    );
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    assert_eq!(flow.title(), "Untitled \u{2014} Paint");
    flow.changed(Instant::now());
    assert_eq!(flow.title(), "\u{2022} Untitled \u{2014} Paint");
    flow.call_it(Some("Holiday film".to_owned()));
    assert_eq!(flow.title(), "\u{2022} Holiday film \u{2014} Paint");
}

#[test]
fn save_writes_to_its_own_file_and_asks_only_when_there_is_none() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    let chosen = directory.join("mine.png");
    explorer.choosing(&chosen);
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    assert_eq!(flow.save(), Step::Nothing);
    let question = explorer.last();
    assert_eq!(question.purpose(), Purpose::Save);
    assert_eq!(
        question.name(),
        "picture",
        "File Explorer gives the app's name the ending of the kind of file it offers"
    );
    assert_eq!(question.filters()[0].label, "Pictures");
    assert_eq!(answered(&mut flow), Step::Save(chosen.clone()));
    assert!(!flow.standing());
    assert_eq!(flow.saved(&chosen), Step::Nothing);
    assert!(!flow.unsaved());
    assert_eq!(flow.title(), "mine.png \u{2014} Paint");
    assert_eq!(flow.recent().files(), std::slice::from_ref(&chosen));

    flow.changed(Instant::now());
    assert_eq!(flow.save(), Step::Save(chosen));
    assert_eq!(explorer.times_asked(), 1, "nothing asked the second time");
    assert!(!flow.standing());
}

fn native_in(directory: &Directory, trusted: fn(u32) -> bool) -> Flow<&'static str> {
    let owner = super::save_order::Owner::open_trusting_for_test(&directory.join("order"), trusted)
        .unwrap();
    flow_in(directory).with_save_order(super::save_order::Service::from_owner(owner))
}

fn picture(
    content: &'static [u8],
) -> impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, String> + Send + 'static {
    move |destination| {
        use std::io::Write;
        let mut stage = seeddesk_atomic_file::Replacing::create_exact(destination)
            .map_err(|error| error.to_string())?;
        stage
            .write_all(content)
            .map_err(|error| error.to_string())?;
        Ok(stage)
    }
}

fn agreeing_to_replace(path: PathBuf) -> impl FnOnce(&FileQuestion) -> Answer {
    move |_| Answer::Files {
        files: vec![path.clone()],
        replace: vec![path],
        filter: 0,
    }
}

#[test]
fn something_appearing_at_a_name_chosen_free_fails_the_save_and_keeps_the_edits() {
    use super::save_order::Publication;
    let directory = Directory::new("document-free-name");
    let explorer = Explorer::new();
    let chosen = directory.join("mine.png");
    explorer.choosing(&chosen);
    let mut flow = native_in(&directory, super::background::own_or_system);
    flow.changed(Instant::now());
    assert_eq!(flow.save(), Step::Nothing);
    assert_eq!(answered(&mut flow), Step::Save(chosen.clone()));
    assert_eq!(flow.publication_for(&chosen), Publication::New);
    // Another account makes a file there while the picture is encoded.
    directory.write("mine.png", b"theirs");

    flow.save_in_background(chosen.clone(), picture(b"mine"));
    let finished = flow.finish_saves_for_test();

    assert_eq!(finished.len(), 1);
    assert_eq!(
        finished[0].result,
        super::SaveResult::Failed(crate::localization::format(
            "save.name_taken",
            &[("name", "mine.png")]
        ))
    );
    assert_eq!(std::fs::read(&chosen).unwrap(), b"theirs");
    assert!(flow.unsaved(), "the edits are kept");
    assert_eq!(flow.path(), None);

    explorer.will(agreeing_to_replace(chosen.clone()));
    assert_eq!(flow.save_as(), Step::Nothing);
    assert_eq!(answered(&mut flow), Step::Save(chosen.clone()));
    assert_eq!(flow.publication_for(&chosen), Publication::Replace);
    flow.save_in_background(chosen.clone(), picture(b"mine"));
    assert_eq!(
        flow.finish_saves_for_test()[0].result,
        super::SaveResult::Written
    );
    assert_eq!(std::fs::read(&chosen).unwrap(), b"mine");
    assert!(!flow.unsaved());
}

/// Once a save created the free name, saves queued behind it replace this
/// window's own file, and so does every later save.
#[test]
fn saves_after_the_one_that_created_a_free_name_replace_it() {
    use super::save_order::Publication;
    let directory = Directory::new("document-free-name-queued");
    let explorer = Explorer::new();
    let chosen = directory.join("mine.png");
    explorer.choosing(&chosen);
    let mut flow = flow_in(&directory);
    let script = flow.script_saves_for_test();
    flow.changed(Instant::now());
    flow.save();
    assert_eq!(answered(&mut flow), Step::Save(chosen.clone()));
    flow.save_in_background(chosen.clone(), picture(b"first"));
    script.take_resolution().unwrap().finish(Ok(chosen.clone()));
    assert!(flow.poll_save().is_none());
    flow.changed(Instant::now());
    flow.save_in_background(chosen.clone(), picture(b"second"));
    script.take_resolution().unwrap().finish(Ok(chosen.clone()));
    assert!(flow.poll_save().is_none());
    let first = script.take_write().unwrap();
    assert_eq!(first.publication, Publication::New);
    assert!(
        script.take_write().is_none(),
        "the second waits in the lane"
    );

    first.finish();
    assert_eq!(flow.poll_save().unwrap().result, super::SaveResult::Written);
    let second = script.take_write().unwrap();
    assert_eq!(second.publication, Publication::Replace);
    second.finish();
    assert_eq!(flow.poll_save().unwrap().result, super::SaveResult::Written);

    assert_eq!(std::fs::read(&chosen).unwrap(), b"second");
    assert_eq!(flow.publication_for(&chosen), Publication::Replace);
}

/// A pinned save checks the file it replaces through the very descriptor it
/// publishes against, so a newer file that appears while it is staged stays.
#[test]
fn a_pinned_save_never_replaces_a_file_that_changed_while_it_was_staged() {
    use std::io::Write;
    let directory = Directory::new("document-pinned-save");
    directory.write("pic.png", b"opened");
    let path = directory.join("pic.png");
    let mut flow = native_in(&directory, super::background::own_or_system);
    flow.opened(&path);
    flow.changed(Instant::now());
    let mut save = |meanwhile: Option<&'static [u8]>| {
        let permit = flow.prepare_save().unwrap();
        let shown = path.clone();
        let (tell, changed) = std::sync::mpsc::channel();
        flow.save_in_background_pinned_prepared(permit, path.clone(), move |destination| {
            let mut stage = seeddesk_atomic_file::PinnedReplacing::create_exact(destination.path())
                .map_err(|error| error.to_string())?;
            stage
                .write_all(b"mine")
                .map_err(|error| error.to_string())?;
            if let Some(theirs) = meanwhile {
                seeddesk_atomic_file::write(&shown, theirs).unwrap();
            }
            let published = destination.publish(stage);
            let refused = published
                .as_ref()
                .is_err_and(seeddesk_atomic_file::destination_changed);
            tell.send(refused).unwrap();
            published
                .map(|receipt| receipt.is_some())
                .map_err(|error| error.to_string().into())
        });
        let finished = flow.finish_saves_for_test().remove(0);
        (finished, changed.recv().unwrap(), flow.unsaved())
    };

    let (finished, refused, unsaved) = save(Some(b"theirs"));
    assert!(refused && unsaved, "the edits are kept");
    assert!(finished.current && finished.failure_message.is_some());
    assert!(matches!(finished.result, super::SaveResult::Failed(_)));
    assert_eq!(std::fs::read(&path).unwrap(), b"theirs");

    let (finished, refused, unsaved) = save(None);
    assert!(!refused && !unsaved);
    assert_eq!(finished.result, super::SaveResult::Written);
    assert_eq!(std::fs::read(&path).unwrap(), b"mine");
}

/// The chooser only asked "Replace pic.png?" about a link another account
/// planted; the save refuses it and keeps the edits.
#[test]
fn a_link_another_account_made_refuses_the_save_and_keeps_the_edits() {
    let directory = Directory::new("document-foreign-link");
    // The scratch folder's own path may pass through links of the machine.
    let base = std::fs::canonicalize(&directory.path).unwrap();
    let elsewhere = base.join("bashrc");
    directory.write("bashrc", b"the person's own file");
    let planted = base.join("pic.png");
    std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();
    let explorer = Explorer::new();
    explorer.will(agreeing_to_replace(planted.clone()));
    // A test cannot make a link another account owns; trust no owner.
    let mut flow = native_in(&directory, |_| false);
    flow.changed(Instant::now());
    flow.save();
    assert_eq!(answered(&mut flow), Step::Save(planted.clone()));

    flow.save_in_background(planted.clone(), picture(b"mine"));
    let finished = flow.finish_saves_for_test();

    assert_eq!(
        finished[0].result,
        super::SaveResult::Failed(crate::localization::format(
            "save.link_of_another_account",
            &[("name", "pic.png")]
        ))
    );
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"the person's own file");
    assert!(flow.unsaved(), "the edits are kept");
    assert_eq!(flow.path(), None);
}

#[test]
fn save_as_always_asks_and_starts_beside_the_file() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    let mut flow = flow_in(&directory);
    let path = directory.join("pictures/one.png");
    directory.write("pictures/one.png", b"");
    flow.opened(&path);
    flow.save_as();
    assert!(flow.asking(), "Save as asks");
    let question = explorer.last();
    assert_eq!(question.purpose(), Purpose::Save);
    assert_eq!(question.name(), "one.png");
    assert_eq!(
        question.folder(),
        Some(directory.join("pictures").as_path())
    );
}

/// A file of a kind the app opens and does not write is never written over
/// in the app's own format under its old name: Save asks, offering the name
/// with the app's own ending.
#[test]
fn a_file_the_app_only_reads_is_saved_as_one_it_writes() {
    let directory = Directory::new("document");
    directory.write("holiday.jpg", b"");
    let photo = directory.join("holiday.jpg");
    let kind = kind().opening([Filter::named("Pictures", ["png", "jpg"])]);
    assert!(kind.writes("holiday.png"));
    assert!(!kind.writes("holiday.jpg"));
    assert_eq!(kind.without_foreign_ending("holiday.jpg"), "holiday");
    assert_eq!(kind.without_foreign_ending("holiday.png"), "holiday.png");
    let explorer = Explorer::new();
    let mut flow: Flow<&'static str> = Flow::keeping(
        kind,
        Recent::at(directory.join("state/recent-files.json")),
        Autosave::in_directory(None),
    );
    flow.lay_out(WINDOW);
    flow.opened(&photo);
    flow.changed(Instant::now());
    assert_eq!(flow.save(), Step::Nothing, "asked rather than written over");
    let question = explorer.last();
    assert_eq!(
        question.name(),
        "holiday",
        "File Explorer gives it the ending the app writes"
    );
    assert_eq!(question.filters()[0].label, "Pictures");
}

#[test]
fn a_document_with_nothing_to_lose_closes_without_a_question() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    assert_eq!(flow.close(), Step::Close);
    assert_eq!(flow.new_document(), Step::New);
}

#[test]
fn closing_with_unsaved_changes_asks_and_cancel_keeps_everything() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    assert_eq!(flow.close(), Step::Nothing);
    let (question, answers) = flow.question().expect("a question");
    assert_eq!(question, "Save changes to \u{201c}Untitled\u{201d}?");
    assert_eq!(answers, ["Don't save", "Cancel", "Save"]);
    assert_eq!(key(&mut flow, Key::Escape), Step::Nothing);
    assert!(!flow.standing());
    assert!(flow.unsaved());
}

#[test]
fn dont_save_closes_and_lets_the_changes_go() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    flow.close();
    assert_eq!(flow.answer(Unsaved::Discard), Step::Close);
}

#[test]
fn save_on_the_way_to_closing_closes_once_the_file_is_written() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    let path = directory.join("kept.png");
    flow.opened(&path);
    flow.changed(Instant::now());
    flow.close();
    assert_eq!(key(&mut flow, Key::Enter), Step::Save(path.clone()));
    assert_eq!(
        flow.save_failed(),
        Step::Nothing,
        "a failed save closes nothing"
    );
    assert!(flow.unsaved());

    assert_eq!(flow.save(), Step::Save(path.clone()));
    assert_eq!(flow.saved(&path), Step::Close);
}

#[test]
fn an_untitled_document_saved_on_the_way_out_asks_where_and_may_be_cancelled() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    explorer.closing();
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    flow.close();
    assert_eq!(flow.answer(Unsaved::Save), Step::Nothing);
    assert_eq!(
        explorer.last().purpose(),
        Purpose::Save,
        "File Explorer asks where"
    );
    assert_eq!(answered(&mut flow), Step::Nothing);
    assert!(!flow.standing());

    let path = directory.join("named.png");
    explorer.choosing(&path);
    flow.close();
    flow.answer(Unsaved::Save);
    assert_eq!(answered(&mut flow), Step::Save(path.clone()));
    assert_eq!(flow.saved(&path), Step::Close);
}

#[test]
fn opening_another_file_asks_after_it_was_chosen() {
    let directory = Directory::new("document");
    directory.write("other.png", b"");
    let other = directory.join("other.png");
    let explorer = Explorer::new();
    explorer.closing();
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    assert_eq!(flow.open(), Step::Nothing);
    assert_eq!(explorer.last().purpose(), Purpose::Open);
    assert_eq!(answered(&mut flow), Step::Nothing);
    assert!(!flow.standing(), "nothing asked about a closed question");

    explorer.choosing(&other);
    assert_eq!(flow.open(), Step::Nothing);
    assert_eq!(answered(&mut flow), Step::Nothing, "asked first");
    assert!(flow.question().expect("asked").1.contains(&"Don't save"));
    assert_eq!(flow.answer(Unsaved::Discard), Step::Open(other.clone()));
    assert_eq!(flow.opened(&other), Step::Nothing);
    assert!(!flow.unsaved());
    assert_eq!(flow.title(), "other.png \u{2014} Paint");
}

#[test]
fn a_failed_open_after_dont_save_preserves_the_current_recovery_copy() {
    let directory = Directory::new("document-failed-replacement");
    let unsaved = directory.join("state/unsaved");
    let mut flow = flow_in(&directory);
    let start = Instant::now();
    flow.changed(start);
    flow.keep_copy(b"current unsaved picture".to_vec());
    flow.flush();
    let missing = directory.join("missing.png");
    assert_eq!(flow.open_path(missing.clone()), Step::Nothing);
    assert_eq!(flow.answer(Unsaved::Discard), Step::Open(missing.clone()));
    assert_eq!(flow.open_failed(&missing), Step::Nothing);
    assert!(flow.unsaved());
    assert!(!flow.copy_due(start + QUIET));
    flow.flush();
    flow.finish_recovery_for_test();
    drop(flow);
    let copies = super::recovery::orphans(&unsaved, 1024);
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].bytes, b"current unsaved picture");
}

#[test]
fn starting_a_new_document_asks_first_and_leaves_it_untitled() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    let path = directory.join("old.png");
    flow.opened(&path);
    flow.changed(Instant::now());
    assert_eq!(flow.new_document(), Step::Nothing);
    assert_eq!(flow.answer(Unsaved::Discard), Step::New);
    flow.started();
    assert_eq!(flow.path(), None);
    assert_eq!(flow.title(), "Untitled \u{2014} Paint");
}

#[test]
fn the_open_question_offers_the_files_opened_lately() {
    let directory = Directory::new("document");
    directory.write("a/first.png", b"");
    directory.write("b/second.png", b"");
    let first = directory.join("a/first.png");
    let second = directory.join("b/second.png");
    let explorer = Explorer::new();
    explorer.will(|question| Answer::Item {
        place: 0,
        id: question.places()[0].items[1].id.clone(),
    });
    let mut flow = flow_in(&directory);
    flow.opened(&first);
    flow.opened(&second);
    flow.open();
    let question = explorer.last();
    let place = &question.places()[0];
    assert_eq!(place.label, "Recent files");
    let labels: Vec<&str> = place.items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["second.png", "first.png"], "newest first");
    assert_eq!(
        question.folder(),
        Some(directory.join("b").as_path()),
        "it opens beside the document"
    );
    assert_eq!(answered(&mut flow), Step::Open(first));
}

#[test]
fn a_file_that_could_not_be_opened_because_it_has_gone_leaves_the_list() {
    let directory = Directory::new("document");
    directory.write("gone.png", b"");
    let gone = directory.join("gone.png");
    let mut flow = flow_in(&directory);
    flow.opened(&gone);
    std::fs::remove_file(&gone).unwrap();
    assert_eq!(flow.open_path(gone.clone()), Step::Open(gone.clone()));
    flow.open_failed(&gone);
    assert!(flow.recent().files().is_empty());
}

#[test]
fn an_apps_own_question_answers_with_why_it_was_asked() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    let path = directory.join("holiday.mp4");
    explorer.choosing(&path);
    let mut flow = flow_in(&directory);
    flow.ask(
        "export",
        Asking::new(Purpose::Save, vec![Filter::named("Film", ["mp4"])])
            .called("Export film", "Export")
            .suggesting("holiday")
            .starting_in(directory.path.clone()),
    );
    let question = explorer.last();
    assert_eq!(question.heading(), "Export film");
    assert_eq!(question.verb(), "Export");
    assert_eq!(question.name(), "holiday");
    assert_eq!(question.folder(), Some(directory.path.as_path()));
    assert_eq!(question.filters()[0].label, "Film");
    assert_eq!(answered(&mut flow), Step::Chose("export", path));
    assert!(!flow.unsaved(), "exporting is not saving the document");
}

/// While File Explorer asks, nothing draws over it, input is ignored, the flow polls every
/// [`Asked::POLL`], and other file/leave prompts are blocked.
/// Closing the window still closes it.
#[test]
fn while_file_explorer_asks_the_window_waits_for_its_answer() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    let mut flow = flow_in(&directory);
    let now = Instant::now();
    assert_eq!(flow.open(), Step::Nothing);
    assert!(flow.asking() && flow.standing());
    assert_eq!(flow.wait(now), Some(Asked::POLL));
    assert_eq!(flow.poll(), Some((false, Step::Nothing)), "still choosing");
    assert_eq!(
        flow.key(Key::Enter, plain(), None),
        Some(Step::Nothing),
        "the flow takes the window's keys and does nothing with them"
    );
    assert_eq!(flow.press(), Some(false));
    assert_eq!(flow.scroll(1.0), Some(false));
    assert!(flow.question().is_none());
    let mut hierarchy = crate::widget::Hierarchy::default();
    assert!(!flow.inspect(&mut hierarchy, 1.0, 1.0));

    assert_eq!(flow.save_as(), Step::Nothing);
    assert_eq!(explorer.times_asked(), 1, "one question at a time");
    assert!(flow
        .take_trouble()
        .is_some_and(|trouble| trouble.contains("File Explorer")));
    assert_eq!(flow.new_document(), Step::Nothing);
    assert!(flow.take_trouble().is_some());

    let chosen = directory.join("chosen.png");
    assert!(stand_in::answer_waiting(chose(chosen.clone())));
    assert_eq!(answered(&mut flow), Step::Open(chosen));

    flow.open();
    assert_eq!(flow.close(), Step::Close);
}

/// A question File Explorer could not put says why, and the flow carries on
/// as though nothing had been asked.
#[test]
fn a_question_that_could_not_be_put_says_why() {
    let directory = Directory::new("document");
    let explorer = Explorer::new();
    explorer.will(|_| Answer::Unavailable("Unlock the desktop first.".to_owned()));
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    flow.close();
    flow.answer(Unsaved::Save);
    assert_eq!(answered(&mut flow), Step::Nothing, "nothing closes");
    assert_eq!(
        flow.take_trouble().as_deref(),
        Some("Unlock the desktop first.")
    );
    assert_eq!(flow.take_notice(), None, "it is not a recovery failure");
    assert!(!flow.standing());
    assert!(flow.unsaved());
}

#[test]
fn a_copy_of_unsaved_work_is_kept_after_a_pause_and_removed_by_saving() {
    let directory = Directory::new("document");
    let unsaved = directory.join("state/unsaved");
    let mut flow = flow_in(&directory);
    let start = Instant::now();
    assert!(!flow.copy_due(start + QUIET), "nothing to copy");
    flow.changed(start);
    assert_eq!(flow.wait(start), Some(QUIET));
    assert!(!flow.copy_due(start + QUIET - Duration::from_millis(1)));
    assert!(flow.copy_due(start + QUIET));
    flow.keep_copy(b"the picture".to_vec());
    flow.flush();
    assert!(!flow.copy_due(start + QUIET));
    assert!(
        super::recovery::orphans(&unsaved, 1024).is_empty(),
        "a live window's copy is its own"
    );
    let path = directory.join("saved.png");
    flow.saved(&path);
    flow.flush();
    flow.finish_recovery_for_test();
    drop(flow);
    assert!(super::recovery::orphans(&unsaved, 1024).is_empty());
}

#[test]
fn the_next_window_offers_back_what_a_crashed_one_had_not_saved() {
    let directory = Directory::new("document");
    let unsaved = directory.join("state/unsaved");
    let original = directory.join("holiday.png");
    {
        let mut crashed = flow_in(&directory);
        crashed.opened(&original);
        crashed.changed(Instant::now());
        crashed.keep_copy(b"half a picture".to_vec());
        crashed.flush();
        crashed.finish_recovery_for_test();
    }
    let mut next = flow_in(&directory);
    next.look_in(&unsaved);
    next.flush_recovery_scan();
    let (title, answers) = next.question().expect("asked about the copy");
    assert_eq!(title, "Recover unsaved work?");
    assert_eq!(answers, ["Discard", "Not now", "Recover"]);
    let step = key(&mut next, Key::Enter);
    assert_eq!(
        step,
        Step::Recover(Recovery {
            name: "holiday.png".to_owned(),
            path: Some(original.clone()),
            bytes: b"half a picture".to_vec(),
        })
    );
    assert_eq!(next.recovered(Instant::now()), Step::Nothing);
    assert!(next.unsaved());
    assert_eq!(next.path(), Some(original.as_path()));
    assert_eq!(next.title(), "\u{2022} holiday.png \u{2014} Paint");
    // Crashing again leaves the copy where it was.
    drop(next);
    let mut third = flow_in(&directory);
    third.look_in(&unsaved);
    third.flush_recovery_scan();
    assert!(third.question().is_some());
    assert_eq!(third.answer_recovery(Recovered::Discard), Step::Nothing);
    assert!(!third.standing());
    drop(third);
    finish_retirements_for_test();
    let mut fourth = flow_in(&directory);
    fourth.look_in(&unsaved);
    fourth.flush_recovery_scan();
    assert!(fourth.question().is_none(), "a discarded copy is gone");
}

#[test]
fn not_now_keeps_the_copy_for_the_next_start() {
    let directory = Directory::new("document");
    let unsaved = directory.join("state/unsaved");
    {
        let mut crashed = flow_in(&directory);
        crashed.changed(Instant::now());
        crashed.keep_copy(b"words".to_vec());
        crashed.finish_recovery_for_test();
    }
    let mut next = flow_in(&directory);
    next.look_in(&unsaved);
    next.flush_recovery_scan();
    assert_eq!(key(&mut next, Key::Escape), Step::Nothing);
    assert!(!next.standing());
    drop(next);
    finish_retirements_for_test();
    let mut again = flow_in(&directory);
    again.look_in(&unsaved);
    again.flush_recovery_scan();
    assert!(again.question().is_some());
}

#[test]
fn recovering_into_a_changed_document_asks_about_the_changes_first() {
    let directory = Directory::new("document");
    let unsaved = directory.join("state/unsaved");
    {
        let mut crashed = flow_in(&directory);
        crashed.changed(Instant::now());
        crashed.keep_copy(b"old".to_vec());
        crashed.finish_recovery_for_test();
    }
    let mut next = flow_in(&directory);
    next.changed(Instant::now());
    next.keep_copy(b"current".to_vec());
    next.flush();
    next.look_in(&unsaved);
    next.flush_recovery_scan();
    assert_eq!(next.answer_recovery(Recovered::Recover), Step::Nothing);
    let (title, _) = next.question().expect("asked about this window's changes");
    assert!(title.starts_with("Save changes"));
    assert!(matches!(next.answer(Unsaved::Discard), Step::Recover(_)));
    next.recovered(Instant::now());
    drop(next);
    let copies = super::recovery::orphans(&unsaved, 1024);
    assert_eq!(copies.len(), 1, "the replaced document's copy is retired");
    assert_eq!(copies[0].bytes, b"old");
}

#[test]
fn a_failed_recovery_after_dont_save_preserves_both_documents_copies() {
    let directory = Directory::new("document-failed-recovery");
    let unsaved = directory.join("state/unsaved");
    {
        let mut crashed = flow_in(&directory);
        crashed.changed(Instant::now());
        crashed.keep_copy(b"old".to_vec());
        crashed.flush();
        crashed.finish_recovery_for_test();
    }
    let mut next = flow_in(&directory);
    next.changed(Instant::now());
    next.keep_copy(b"current".to_vec());
    next.flush();
    next.look_in(&unsaved);
    next.flush_recovery_scan();
    assert_eq!(next.answer_recovery(Recovered::Recover), Step::Nothing);
    assert!(matches!(next.answer(Unsaved::Discard), Step::Recover(_)));
    assert_eq!(next.recover_failed(), Step::Nothing);
    assert!(next.unsaved());
    next.flush();
    next.finish_recovery_for_test();
    drop(next);
    finish_retirements_for_test();
    let mut bytes: Vec<_> = super::recovery::orphans(&unsaved, 1024)
        .into_iter()
        .map(|orphan| orphan.bytes.clone())
        .collect();
    bytes.sort();
    assert_eq!(bytes, [b"current".to_vec(), b"old".to_vec()]);
}

#[test]
fn superseded_recovery_is_kept_quietly_and_only_releases_its_own_continuation() {
    for continuation in [super::Then::Recover, super::Then::Close] {
        let directory = Directory::new("superseded-recovery");
        let unsaved = directory.join("state/unsaved");
        for written in 1..=2 {
            let mut slot = super::recovery::Slot::claim(&unsaved).unwrap();
            slot.store(
                &super::recovery::Description {
                    name: "old".into(),
                    path: None,
                    written,
                },
                b"old payload",
            )
            .unwrap();
        }
        let mut flow = flow_in(&directory);
        flow.look_in(&unsaved);
        flow.flush_recovery_scan();
        assert!(matches!(
            flow.answer_recovery(Recovered::Recover),
            Step::Recover(_)
        ));
        flow.changed(Instant::now());
        flow.then = Some(continuation.clone());
        let remaining = flow.orphans.len();
        assert!(remaining > 0);
        flow.recovery_superseded();
        assert!(flow.recovering.is_none());
        assert!(flow.question().is_none());
        assert!(flow.loading_recovery.is_none());
        assert_eq!(flow.orphans.len(), remaining, "no next recovery is asked");
        assert!(flow.unsaved());
        assert_eq!(
            flow.then,
            (continuation != super::Then::Recover).then_some(continuation)
        );
        finish_retirements_for_test();
        assert_eq!(
            super::recovery::scan(&unsaved).orphans.len(),
            1,
            "the superseded copy is released; the unasked copy remains claimed by this flow"
        );
        drop(flow);
        finish_retirements_for_test();
        assert_eq!(
            super::recovery::scan(&unsaved).orphans.len(),
            2,
            "both copies remain on disk for later"
        );
    }
}

#[test]
fn a_copy_written_today_says_its_time_and_an_older_one_its_date() {
    let zone = crate::localtime::TimeZone::fixed(0);
    let noon = 1_759_579_200; // `2025-10-04 12:00 UTC`
    assert_eq!(when_at(noon, noon + 60, &zone), "12:00");
    assert_eq!(when_at(noon - 86_400, noon, &zone), "2025-10-03 12:00");
}

#[test]
fn what_stands_is_drawn_over_the_window_and_answers_point_at() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    flow.close();
    let (width, height) = (WINDOW.width, WINDOW.height);
    let mut bytes = vec![0; (width * height * 4) as usize];
    let mut canvas = crate::canvas::Canvas::new(&mut bytes, width, height, 1);
    flow.paint(&mut canvas, WINDOW);
    crate::frame_png::keep(&bytes, width, height, 1);
    let areas = flow.question_areas();
    assert!(!areas.is_empty());
    let mut hierarchy = crate::widget::Hierarchy::default();
    assert!(flow.inspect(&mut hierarchy, 1.0, 1.0));
    assert!(flow.pointer_moved(Some((1, 1))).is_some());
    assert!(flow.press().is_some(), "the question takes the press");
    assert_eq!(
        flow.release(0),
        Some(Step::Nothing),
        "a press behind the question cancels it"
    );
    assert!(!flow.standing());
    assert!(flow.unsaved());
}

#[test]
fn nothing_standing_leaves_every_event_to_the_window() {
    let directory = Directory::new("document");
    let mut flow = flow_in(&directory);
    assert_eq!(flow.key(Key::Enter, plain(), None), None);
    assert_eq!(flow.pointer_moved(Some((3, 3))), None);
    assert_eq!(flow.press(), None);
    assert_eq!(flow.release(0), None);
    assert_eq!(flow.scroll(1.0), None);
    assert_eq!(flow.poll(), None);
    let mut hierarchy = crate::widget::Hierarchy::default();
    assert!(!flow.inspect(&mut hierarchy, 1.0, 1.0));
}

#[test]
fn modal_commands_disable_the_document_and_cannot_answer_after_dismissal() {
    use crate::commands::{Command, Table, DOCUMENT_COMMAND_START};
    use crate::icon::Common;
    let directory = Directory::new("document-commands");
    let mut flow = flow_in(&directory);
    flow.changed(Instant::now());
    assert_eq!(flow.close(), Step::Nothing);
    let table = crate::commands::document(Table::new([Command::new(1, "New", Common::New)]), &flow);
    assert!(!table.get(1).unwrap().enabled);
    assert_eq!(table.get(DOCUMENT_COMMAND_START + 2).unwrap().name, "Save");
    assert_eq!(
        flow.window_command(DOCUMENT_COMMAND_START + 1),
        Some(Step::Nothing)
    );
    assert!(!flow.standing());
    assert_eq!(flow.window_command(DOCUMENT_COMMAND_START + 2), None);
}

#[test]
fn flushing_recovery_writes_the_latest_submitted_state() {
    let directory = Directory::new("flow-latest-recovery");
    let unsaved = directory.join("state/unsaved");
    let mut flow = flow_in(&directory);
    flow.keep_copy(b"older".to_vec());
    flow.keep_copy(b"latest".to_vec());
    flow.flush();
    flow.finish_recovery_for_test();
    drop(flow);
    assert_eq!(super::recovery::orphans(&unsaved, 0)[0].bytes, b"latest");
}

#[test]
fn recovery_questions_load_one_candidate_at_a_time() {
    let directory = Directory::new("one-recovery-payload");
    let unsaved = directory.join("state/unsaved");
    for written in 1..=3 {
        let mut slot = super::recovery::Slot::claim(&unsaved).unwrap();
        slot.store(
            &super::recovery::Description {
                name: format!("copy-{written}"),
                path: None,
                written,
            },
            &vec![written as u8; 256 * 1024],
        )
        .unwrap();
    }
    let mut flow = flow_in(&directory);
    let scan = super::recovery::scan(&unsaved);
    assert_eq!(scan.orphans.len(), 3);
    assert!(flow.recovering.is_none());
    flow.scanned_recovery(Ok(scan), false);
    assert_eq!(flow.orphans.len(), 2);
    assert!(flow.recovering.is_none());
    flow.flush_recovery_scan();
    assert_eq!(flow.recovering.as_ref().unwrap().bytes, vec![1; 256 * 1024]);
    flow.answer_recovery(Recovered::Later);
    assert!(flow.recovering.is_none());
    assert_eq!(flow.orphans.len(), 1);
    flow.flush_recovery_scan();
    assert_eq!(flow.recovering.as_ref().unwrap().bytes, vec![2; 256 * 1024]);
    flow.answer_recovery(Recovered::Discard);
    flow.flush_recovery_scan();
    assert_eq!(flow.recovering.as_ref().unwrap().bytes, vec![3; 256 * 1024]);
}

#[test]
fn startup_with_a_path_edits_or_a_modal_releases_all_recovery_claims() {
    for reason in 0..3 {
        let directory = Directory::new("suppressed-recovery-claims");
        let unsaved = directory.join("state/unsaved");
        for written in 1..=3 {
            let mut slot = super::recovery::Slot::claim(&unsaved).unwrap();
            slot.store(
                &super::recovery::Description {
                    name: "copy".into(),
                    path: None,
                    written,
                },
                b"payload",
            )
            .unwrap();
        }
        let _explorer = Explorer::new();
        let mut flow = flow_in(&directory);
        let scan = super::recovery::scan(&unsaved);
        match reason {
            0 => {
                flow.opened(&directory.join("already-open.png"));
            }
            1 => flow.changed(Instant::now()),
            _ => {
                flow.open();
            }
        }
        flow.scanned_recovery(Ok(scan), false);
        assert!(flow.orphans.is_empty());
        assert!(flow.loading_recovery.is_none());
        assert!(flow.recovering.is_none());
        finish_retirements_for_test();
        assert_eq!(super::recovery::scan(&unsaved).orphans.len(), 3);
    }
}

#[test]
fn completing_a_scan_for_test_leaves_normal_poll_to_settle_startup_recovery() {
    let directory = Directory::new("ready-startup-recovery");
    let unsaved = seed_unsaved(&directory);
    let mut flow = flow_in(&directory);
    let scan = super::recovery::scan(&unsaved);
    assert_eq!(scan.orphans.len(), 1);
    flow.scanning = Some(crate::saved::ReadTask::ready(Ok(scan)));
    flow.finish_recovery_scan_for_test();
    assert!(
        flow.scanning.is_some(),
        "completion does not consume discovery"
    );
    assert!(flow.orphans.is_empty());
    assert!(flow.loading_recovery.is_none());
    assert!(!flow.standing());
    flow.opened(&directory.join("launched.png"));
    assert_eq!(flow.poll(), Some((true, Step::Nothing)));
    assert!(flow.scanning.is_none());
    assert!(flow.orphans.is_empty());
    assert!(flow.loading_recovery.is_none());
    assert!(flow.recovering.is_none());
    assert!(
        !flow.standing(),
        "ordinary polling does not offer recovery over the launch path"
    );
    finish_retirements_for_test();
    assert_eq!(
        super::recovery::scan(&unsaved).orphans.len(),
        1,
        "the suppressed copy stays for a later start"
    );
}

#[test]
fn completing_a_load_for_test_leaves_normal_poll_to_decide_the_recovery_offer() {
    for launched in [false, true] {
        let directory = Directory::new("ready-startup-recovery-load");
        let unsaved = seed_unsaved(&directory);
        let mut flow = flow_in(&directory);
        let mut scan = super::recovery::scan(&unsaved);
        assert_eq!(scan.orphans.len(), 1);
        let candidate = scan.orphans.pop().unwrap();
        flow.loading_recovery = Some(crate::saved::ReadTask::ready(candidate.load()));
        flow.finish_recovery_load_for_test();
        assert!(
            flow.loading_recovery.is_some(),
            "completion does not consume the payload reply"
        );
        assert!(flow.recovering.is_none());
        assert!(!flow.standing());
        if launched {
            flow.opened(&directory.join("launched.png"));
        }
        assert_eq!(flow.poll(), Some((true, Step::Nothing)));
        assert!(flow.loading_recovery.is_none());
        if launched {
            assert!(flow.recovering.is_none());
            assert!(
                !flow.standing(),
                "ordinary polling does not offer recovery over the launch path"
            );
        } else {
            assert_eq!(flow.question().unwrap().0, "Recover unsaved work?");
            assert_eq!(flow.recovering.as_ref().unwrap().bytes, b"kept payload");
            flow.answer_recovery(Recovered::Later);
        }
        finish_retirements_for_test();
        assert_eq!(
            super::recovery::scan(&unsaved).orphans.len(),
            1,
            "the unconsumed copy stays for a later start"
        );
    }
}

#[test]
fn deferred_recovery_finishes_both_reads_and_uses_the_document_at_release() {
    for launched in [false, true] {
        let directory = Directory::new("deferred-startup-recovery");
        let unsaved = seed_unsaved(&directory);
        let mut flow = flow_in(&directory);
        let scan = super::recovery::scan(&unsaved);
        assert_eq!(scan.orphans.len(), 1);
        flow.scanning = Some(crate::saved::ReadTask::ready(Ok(scan)));
        assert_eq!(
            flow.poll_with_recovery_deferred(true),
            Some((true, Step::Nothing))
        );
        assert!(flow.scanning.is_none());
        assert!(flow.loading_recovery.is_some());
        flow.finish_recovery_load_for_test();
        assert_eq!(
            flow.poll_with_recovery_deferred(true),
            Some((true, Step::Nothing))
        );
        assert!(flow.loading_recovery.is_none());
        assert_eq!(
            flow.deferred_recovery.as_ref().unwrap().bytes,
            b"kept payload"
        );
        assert!(flow.recovering.is_none());
        assert!(!flow.standing());
        assert_eq!(flow.poll_with_recovery_deferred(true), None);
        if launched {
            flow.opened(&directory.join("launched.png"));
        }
        assert_eq!(flow.poll(), Some((true, Step::Nothing)));
        assert!(flow.deferred_recovery.is_none());
        if launched {
            assert!(flow.recovering.is_none());
            assert!(
                !flow.standing(),
                "the successful launch suppresses the old offer"
            );
        } else {
            assert_eq!(flow.question().unwrap().0, "Recover unsaved work?");
            assert_eq!(flow.recovering.as_ref().unwrap().bytes, b"kept payload");
            flow.answer_recovery(Recovered::Later);
        }
        finish_retirements_for_test();
        assert_eq!(super::recovery::scan(&unsaved).orphans.len(), 1);
    }
}

#[test]
fn deferred_recovery_polling_still_delivers_chooser_answers_on_the_same_tick() {
    let directory = Directory::new("deferred-recovery-chooser");
    let unsaved = seed_unsaved(&directory);
    let mut flow = flow_in(&directory);
    let scan = super::recovery::scan(&unsaved);
    flow.scanning = Some(crate::saved::ReadTask::ready(Ok(scan)));
    assert_eq!(
        flow.poll_with_recovery_deferred(true),
        Some((true, Step::Nothing))
    );
    flow.finish_recovery_load_for_test();
    let chosen = directory.join("chosen.png");
    let explorer = Explorer::new();
    explorer.choosing(&chosen);
    assert_eq!(flow.open(), Step::Nothing);
    assert!(flow.asking());
    assert_eq!(
        flow.poll_with_recovery_deferred(true),
        Some((true, Step::Open(chosen.clone())))
    );
    assert!(!flow.asking());
    assert!(flow.loading_recovery.is_none());
    assert!(flow.deferred_recovery.is_some());
    assert!(flow.recovering.is_none());
    assert!(!flow.standing());
    flow.opened(&chosen);
    assert_eq!(flow.poll(), Some((true, Step::Nothing)));
    assert!(flow.deferred_recovery.is_none());
    assert!(!flow.standing());
    finish_retirements_for_test();
    assert_eq!(super::recovery::scan(&unsaved).orphans.len(), 1);
}

#[test]
fn deferred_recovery_reports_a_failed_payload_read_without_waiting_for_launch() {
    let directory = Directory::new("deferred-recovery-refusal");
    let mut flow = flow_in(&directory);
    flow.loading_recovery = Some(crate::saved::ReadTask::ready(Err(
        "payload could not be read".into(),
    )));
    assert_eq!(
        flow.poll_with_recovery_deferred(true),
        Some((true, Step::Nothing))
    );
    assert_eq!(
        flow.take_notice().as_deref(),
        Some("payload could not be read")
    );
    assert!(flow.deferred_recovery.is_none());
    assert!(flow.loading_recovery.is_none());
    assert!(!flow.standing());
    assert_eq!(flow.poll_with_recovery_deferred(true), None);
}

#[test]
fn explicitly_reworded_filters_preserve_rules_and_a_standing_request() {
    let explorer = Explorer::new();
    let mut flow = Flow::<&str>::unkept(kind().opening([
        Filter::named("All pictures", ["png", "jpg"]),
        Filter::named("JPEG pictures", ["jpg"]),
    ]));
    let original = flow.kind().opens.clone();
    explorer.closing();
    flow.open();
    assert!(flow.asking());
    assert_eq!(explorer.times_asked(), 1);
    let asked = explorer.last();
    assert!(flow.reword_filters("PNG-Bilder", &["Alle Bilder", "JPEG-Bilder"]));
    assert_eq!(explorer.times_asked(), 1);
    assert!(flow.asking());
    assert_eq!(asked.filters()[0].label, "All pictures");
    assert_eq!(asked.filters()[1].label, "JPEG pictures");
    for (before, after) in original.iter().zip(&flow.kind().opens) {
        assert_eq!(before.extensions(), after.extensions());
        assert_eq!(before.rules(), after.rules());
        assert_eq!(before.default_extension(), after.default_extension());
    }
    assert_eq!(flow.kind().app, "Paint");
    assert_eq!(flow.kind().suggested, "picture");
    assert!(!flow.reword_filters("invalid count", &["one"]));
    assert_eq!(flow.kind().saves[0].label, "PNG-Bilder");
    let _ = flow.poll();
    explorer.closing();
    flow.open();
    assert_eq!(explorer.last().filters()[0].label, "Alle Bilder");
    assert_eq!(explorer.last().filters()[1].label, "JPEG-Bilder");
    assert_eq!(explorer.times_asked(), 2);
}

/// A Save As chooser from an earlier document is withdrawn when a pending read replaces it,
/// preventing it from writing the replacement under the old name.
/// An answer arriving before the replacement still saves the original document.
#[test]
fn a_save_as_chooser_is_withdrawn_when_a_pending_read_replaces_its_document() {
    let directory = Directory::new("document-save-as-replaced");
    let explorer = Explorer::new();
    let mut flow = flow_in(&directory);
    let first = directory.join("first.png");
    let second = directory.join("second.png");
    flow.opened(&first);

    assert_eq!(flow.open_path(second.clone()), Step::Open(second.clone()));
    let read = flow.begin_read();
    assert_eq!(flow.save_as(), Step::Nothing);
    assert!(flow.asking());
    assert_eq!(explorer.last().purpose(), Purpose::Save);
    assert!(flow.read_is_current(&read), "Save As leaves the read alone");

    assert_eq!(flow.opened_for(&read, &second), Some(Step::Nothing));
    assert_eq!(flow.path(), Some(second.as_path()));
    assert!(
        !flow.asking() && !flow.standing(),
        "the chooser was withdrawn"
    );
    assert!(
        !stand_in::answer_waiting(chose(directory.join("for-first.png"))),
        "nobody waits for the withdrawn chooser's answer"
    );
    assert_eq!(flow.poll(), None, "no stale answer becomes a save");
    assert_eq!(explorer.times_asked(), 1);

    let third = directory.join("third.png");
    let kept = directory.join("kept.png");
    assert_eq!(flow.open_path(third.clone()), Step::Open(third.clone()));
    let read = flow.begin_read();
    assert_eq!(flow.save_as(), Step::Nothing);
    assert!(stand_in::answer_waiting(chose(kept.clone())));
    assert_eq!(answered(&mut flow), Step::Save(kept));
    assert_eq!(flow.opened_for(&read, &third), Some(Step::Nothing));
    assert_eq!(flow.path(), Some(third.as_path()));
}

#[test]
fn starting_or_opening_a_document_withdraws_the_previous_documents_save_as_chooser() {
    let directory = Directory::new("document-save-as-started");
    let _explorer = Explorer::new();
    let mut flow = flow_in(&directory);
    let first = directory.join("first.png");
    flow.opened(&first);

    assert_eq!(flow.save_as(), Step::Nothing);
    assert!(flow.asking());
    assert_eq!(flow.started(), Step::Nothing);
    assert!(!flow.standing(), "a new document withdrew the chooser");
    assert!(!stand_in::answer_waiting(chose(directory.join("a.png"))));
    assert_eq!(flow.poll(), None);

    assert_eq!(flow.save_as(), Step::Nothing);
    assert!(flow.asking());
    assert_eq!(flow.opened(&first), Step::Nothing);
    assert!(!flow.standing(), "an opened file withdrew the chooser");
    assert!(!stand_in::answer_waiting(chose(directory.join("b.png"))));
    assert_eq!(flow.poll(), None);
}
