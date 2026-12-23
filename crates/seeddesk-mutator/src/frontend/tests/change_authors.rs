//! Who wrote what on a coordinator's Changes card (`frontend/change_authors.rs`):
//! a tree of chats on a real repository, with the chat store's records of who
//! started whom, and the card the window reads for it.

use super::*;
use crate::frontend::change_authors::{ChangedFilesAuthors, FileAuthors, Writer};
use crate::frontend::changed_files::{
    load_changed_files_panel, read_changed_files, ChangedFilesTimings,
};
use crate::frontend::headless::HeadlessMutator;
use crate::performance::support;
use crate::{
    changed_files_untrusted_writers_color, changed_files_writers_color, ChildGateMode,
    CoordinatorSetter,
};

const ROOT: &str = "a0000000000000000000000000000083";
const MIDDLE: &str = "b0000000000000000000000000000101";
const SIBLING: &str = "d0000000000000000000000000000140";
const LEAF: &str = "c0000000000000000000000000000135";

/// A Flagship model, which is trusted with the gate and the VM harness, and
/// a model that is not, whichever they are today. The trusted one is the
/// Flagship model with the longest name, so a writer chain naming it is sure
/// to overflow the card where a case shortens it, however short the names of
/// the other Flagship models are.
fn trusted_model() -> AgentModel {
    AgentModel::DURABLE
        .into_iter()
        .filter(|model| model.repair_model().is_flagship())
        .max_by_key(|model| model.label().chars().count())
        .expect("the picker's top row offers a model")
}

fn untrusted_model() -> AgentModel {
    AgentModel::DURABLE
        .into_iter()
        .find(|model| !model.repair_model().is_flagship())
        .expect("not every model is a Flagship model")
}

fn branch(identity: &str, number: u64) -> String {
    format!("mutator/{identity}/chat-{number}")
}

fn commit(repository: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (path, text) in files {
        let path = repository.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, text).unwrap();
    }
    run_git(repository, &["add", "-A"]);
    run_git(repository, &["commit", "-q", "-m", message]);
    head_of(repository)
}

fn start_branch(checkout: &Path, name: &str, start: &str) {
    run_git(checkout, &["branch", name, start]);
    run_git(checkout, &["checkout", "-q", name]);
}

/// The chat at `identity` in the window's list, taking in a chat the store
/// already holds the way discovery would.
fn listed(headless: &mut HeadlessMutator, identity: &str) -> usize {
    if let Some(index) = headless
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == identity)
    {
        return index;
    }
    let store = headless.mutator.chat_store.clone();
    let loaded = open_chat_log(&store.log_path(identity))
        .unwrap()
        .expect("the chat is stored");
    assert!(headless
        .mutator
        .adopt_discovered_chat(identity, shared_entry_from_log(&store, loaded)));
    headless.chat_index_of(identity)
}

fn created(
    identity: &str,
    number: u64,
    model: AgentModel,
    worktree: &Path,
    base_branch: &str,
    base_oid: &str,
) -> TranscriptRecord {
    TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: identity.to_owned(),
        chat: number,
        agent: Some(ChatAgent::chosen(model)),
        backend: None,
        model: None,
        branch: branch(identity, number),
        worktree: worktree.to_path_buf(),
        base_branch: base_branch.to_owned(),
        base_oid: base_oid.to_owned(),
        workspace_deferred: false,
        worktrees_on_demand: false,
        created_unix_ms: 1,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    }
}

fn record_child(
    store: &ChatStore,
    record: &TranscriptRecord,
    parent: &str,
    start: &str,
    reported: &str,
) {
    let TranscriptRecord::Created {
        uuid, base_branch, ..
    } = record
    else {
        unreachable!("a chat's record begins with its identity line")
    };
    drop(store.create_recorder(record).unwrap());
    store
        .write_chat_worktree(
            uuid,
            &crate::ChatWorktreeRecord {
                repository: crate::SEEDDESK_REPOSITORY_NAME.to_owned(),
                start_oid: start.to_owned(),
                base_branch: base_branch.clone(),
                base_oid: start.to_owned(),
                opened: true,
            },
        )
        .unwrap();
    seed_child(store, uuid, parent, ChildGateMode::NoGates, false);
    store
        .write_child_report(
            uuid,
            &test_child_report(Some(reported), None, false, "Done.", 1),
        )
        .unwrap();
}

/// 4-chat coordinator tree: trusted root 83 -> trusted middle 101 -> untrusted leaf 135, plus
/// untrusted sibling 140, with fast-forwards, merges, and uncommitted root draft.
/// Each chat uses its own checkout beside canonical, which ends on root's branch as root's
/// worktree.
fn coordinator_tree() -> (HeadlessMutator, usize, PathBuf) {
    let (temporary, canonical) = test_repository();
    let base = head_of(&canonical);
    let (trusted, untrusted) = (trusted_model(), untrusted_model());
    let root_branch = branch(ROOT, 83);
    let middle_branch = branch(MIDDLE, 101);

    let repository = temporary.path().join("chats");
    run_git(
        &canonical,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &root_branch,
            repository.to_str().unwrap(),
            &base,
        ],
    );
    let root_start = commit(&repository, &[("src/root.rs", "// root\n")], "root");

    start_branch(&repository, &middle_branch, &root_start);
    let middle_start = commit(
        &repository,
        &[("scripts/middle.py", "# middle\n")],
        "middle",
    );
    start_branch(&repository, &branch(LEAF, 135), &middle_start);
    let leaf = commit(
        &repository,
        &[
            ("scripts/leaf.py", "# leaf\n"),
            ("src/leaf.rs", "// leaf\n"),
        ],
        "leaf",
    );
    run_git(&repository, &["checkout", "-q", &middle_branch]);
    run_git(
        &repository,
        &["merge", "-q", "--ff-only", &branch(LEAF, 135)],
    );
    let middle = head_of(&repository);

    run_git(&repository, &["checkout", "-q", &root_branch]);
    commit(
        &repository,
        &[("scripts/root.py", "# root\n")],
        "root harness",
    );
    run_git(
        &repository,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge chat 101",
            &middle_branch,
        ],
    );
    let merged = head_of(&repository);
    start_branch(&repository, &branch(SIBLING, 140), &merged);
    let sibling = commit(
        &repository,
        &[("tests/vm/sibling_case.py", "# sibling\n")],
        "sibling",
    );
    run_git(&repository, &["checkout", "-q", &root_branch]);
    run_git(
        &repository,
        &["merge", "-q", "--ff-only", &branch(SIBLING, 140)],
    );
    seeddesk_atomic_file::write(repository.join("src/draft.rs"), "// draft\n").unwrap();

    let mut headless = HeadlessMutator::open_in(temporary, canonical);
    let store = headless.mutator.chat_store.clone();
    record_child(
        &store,
        &created(MIDDLE, 101, trusted, &repository, &root_branch, &root_start),
        ROOT,
        &root_start,
        &middle,
    );
    record_child(
        &store,
        &created(
            LEAF,
            135,
            untrusted,
            &repository,
            &middle_branch,
            &middle_start,
        ),
        MIDDLE,
        &middle_start,
        &leaf,
    );
    record_child(
        &store,
        &created(SIBLING, 140, untrusted, &repository, &root_branch, &merged),
        ROOT,
        &merged,
        &sibling,
    );
    seed_coordinator(&store, ROOT, CoordinatorSetter::Person);
    seed_coordinator(
        &store,
        MIDDLE,
        CoordinatorSetter::Parent {
            chat: ROOT.to_owned(),
        },
    );
    let index =
        headless.store_recorded_chat(&created(ROOT, 83, trusted, &repository, "main", &base), &[]);
    (headless, index, repository)
}

/// Open the Changes card of the chat at `index` and wait for its worker to
/// read it whole: its list, and on a coordinator's card who wrote each file,
/// which follows the list.
fn read_card(headless: &mut HeadlessMutator, index: usize) -> ChangedFilesPanel {
    headless.mutator.select_chat(index);
    headless.mutator.open_changed_files();
    headless.run_until("the Changes card to be read", |headless| {
        headless.mutator.changed_files.as_ref().is_some_and(|card| {
            !card.loading && !matches!(card.authors, Some(ChangedFilesAuthors::Reading { .. }))
        })
    });
    headless.mutator.changed_files.clone().expect("the card")
}

fn written<'a>(card: &'a ChangedFilesPanel, path: &str) -> &'a FileAuthors {
    let position = card
        .files
        .iter()
        .position(|file| file.path == path)
        .unwrap_or_else(|| panic!("the card lists {path}: {:?}", card.files));
    &card
        .file_authors()
        .expect("the card says who wrote each file")[position]
}

fn named(number: u64, model: AgentModel) -> String {
    format!("chat {number} ({})", model.label())
}

/// A path two levels of children below the coordinator names every chat on
/// the way down, with its model, and a commit a coordinator fast-forwarded
/// onto stays the chat's that made it, at either level.
#[test]
fn a_coordinators_card_names_the_chain_of_chats_that_wrote_each_file() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, _repository) = coordinator_tree();
    let card = read_card(&mut headless, index);
    let (trusted, untrusted) = (trusted_model(), untrusted_model());
    let authors = card.authors.as_ref().expect("a coordinator's card");
    let files = authors.files().unwrap_or_else(|| panic!("{authors:?}"));
    assert_eq!(files.len(), card.files.len());

    let leaf = written(&card, "src/leaf.rs");
    assert_eq!(leaf.writers, [Writer::Chat(3)], "{leaf:?}");
    assert_eq!(
        leaf.line,
        format!(
            "Written by {} ← {} ← {}",
            named(83, trusted),
            named(101, trusted),
            named(135, untrusted)
        )
    );
    let middle = written(&card, "scripts/middle.py");
    assert_eq!(middle.writers, [Writer::Chat(1)], "{middle:?}");
    assert_eq!(
        middle.line,
        format!(
            "Written by {} ← {}",
            named(83, trusted),
            named(101, trusted)
        )
    );
    let sibling = written(&card, "tests/vm/sibling_case.py");
    assert_eq!(
        sibling.writers,
        [Writer::Chat(2)],
        "the root's fast-forward onto chat 140 leaves its commit chat 140's: {sibling:?}"
    );

    // Each file is a row of two lines: its own, then who wrote it, and the
    // card's text holds both, so a sweep copies them.
    assert_eq!(card.lines_per_file(), 2);
    assert_eq!(card.text_lines(), card.files.len() * 2 + 2);
    let position = card
        .files
        .iter()
        .position(|file| file.path == "src/leaf.rs")
        .unwrap();
    assert_eq!(
        changed_files_line_text(&card, card.first_line_of(position) + 1).as_deref(),
        Some(leaf.line.as_str())
    );
    assert!(changed_files_line_text(&card, card.first_line_of(position))
        .unwrap()
        .contains("src/leaf.rs"));

    let layout = headless.mutator.changed_files_card_layout();
    assert_eq!(layout.row_height, changed_files_attributed_row_height());
    let drawn = changed_files_drawn_lines(&headless.mutator.font, layout, &card);
    let writers = drawn
        .iter()
        .find(|line| line.text == leaf.line)
        .expect("the writers' line is drawn");
    let press = (
        f64::from(writers.band.x + 40),
        f64::from(writers.band.y + writers.band.height / 2),
    );
    assert_eq!(
        layout.file_at(press, card.scroll, card.files.len()),
        Some(position)
    );
    headless.draw();
    headless.keep_frame("coordinator-changes-card");
}

#[test]
fn a_coordinators_own_edits_name_the_coordinator() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, _repository) = coordinator_tree();
    let card = read_card(&mut headless, index);
    let own = format!("Written by {}", named(83, trusted_model()));
    for path in ["src/root.rs", "scripts/root.py", "src/draft.rs"] {
        let authors = written(&card, path);
        assert_eq!(authors.writers, [Writer::Chat(0)], "{path}: {authors:?}");
        assert_eq!(authors.line, own, "{path}");
        assert!(!authors.flagged, "{path}");
    }
}

#[test]
fn a_harness_file_from_an_untrusted_model_is_flagged_and_a_trusted_ones_is_not() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, _repository) = coordinator_tree();
    let card = read_card(&mut headless, index);
    let (trusted, untrusted) = (trusted_model(), untrusted_model());

    let gate = written(&card, "scripts/leaf.py");
    assert!(gate.flagged, "{gate:?}");
    assert_eq!(
        gate.line,
        format!(
            "Written by a model not trusted to change the gate: {} ← {} ← {}",
            named(83, trusted),
            named(101, trusted),
            named(135, untrusted)
        )
    );
    let harness = written(&card, "tests/vm/sibling_case.py");
    assert!(harness.flagged, "{harness:?}");
    assert_eq!(
        harness.line,
        format!(
            "Written by a model not trusted to change the VM harness: {} ← {}",
            named(83, trusted),
            named(140, untrusted)
        )
    );
    assert!(!written(&card, "src/leaf.rs").flagged);
    assert!(!written(&card, "scripts/middle.py").flagged);
    assert!(!written(&card, "scripts/root.py").flagged);
    assert!(
        card.subtitle().starts_with(
            "2 files in the gate or VM harness were written by a model not trusted to change \
             them · What this chat did since"
        ),
        "the count comes first, where a subtitle too long for the card still shows it: {}",
        card.subtitle()
    );

    let mut layout = headless.mutator.changed_files_card_layout();
    // This case checks the complete warning and a shortened writer chain.
    // Give the warning its measured half of the row under the chosen face.
    let pixels = themed_text(|typography| typography.review.changed_files_writers);
    let lead = text_width(&headless.mutator.font, &gate.lead, pixels).ceil() as i32;
    let padding = layout.card.width - layout.list.width;
    layout.list.width = layout
        .list
        .width
        .max(2 * lead + changed_files_status_width() + scrollbar_width() + 24);
    layout.card.width = layout.list.width + padding;
    let drawn = changed_files_drawn_lines(&headless.mutator.font, layout, &card);
    let color_of = |text: &str| {
        drawn
            .iter()
            .find(|line| line.text == text)
            .map(|line| line.cells[0].color)
    };
    assert_eq!(
        color_of(&gate.line),
        Some(changed_files_untrusted_writers_color())
    );
    assert_eq!(
        color_of(&written(&card, "scripts/middle.py").line),
        Some(changed_files_writers_color())
    );
    // The flagged line is too long for the card at the window's size, and
    // what it drops is the middle of the chain: the lead and the writer, with
    // its model, both stay.
    let flagged = drawn
        .iter()
        .find(|line| line.text == gate.line)
        .expect("the flagged line is drawn");
    assert_eq!(flagged.cells[0].drawn, gate.lead);
    assert!(
        flagged.cells[1].drawn.starts_with('…')
            && flagged.cells[1].drawn.ends_with(&named(135, untrusted)),
        "{:?}",
        flagged.cells[1].drawn
    );
}

#[test]
fn a_card_for_a_chat_that_is_no_coordinator_is_unchanged() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, _, repository) = coordinator_tree();
    let store = headless.mutator.chat_store.clone();
    let index = listed(&mut headless, LEAF);
    let entry = &headless.mutator.chats[index].shared;
    let (base, base_branch) = (entry.base_oid.clone(), entry.base_branch.clone());
    let card = read_card(&mut headless, index);
    assert_eq!(card.authors, None);
    assert!(!card.files.is_empty());
    let without_a_store = load_changed_files_panel(
        LEAF.to_owned(),
        &headless.mutator.project_root,
        Some(&repository),
        &base,
        &base_branch,
        &[],
        None,
    )
    .unwrap();
    assert_eq!(card, without_a_store);
    let with_a_store = load_changed_files_panel(
        LEAF.to_owned(),
        &headless.mutator.project_root,
        Some(&repository),
        &base,
        &base_branch,
        &[],
        Some(&store),
    )
    .unwrap();
    assert_eq!(with_a_store, without_a_store);
    assert_eq!(card.lines_per_file(), 1);
    assert_eq!(card.text_lines(), card.files.len() + 2);
    assert_eq!(
        headless.mutator.changed_files_card_layout(),
        changed_files_layout(
            headless.mutator.sidebar_width,
            headless.mutator.width,
            headless.mutator.height
        )
    );
}

/// Coordinator card shows its list immediately with 2-line pre-sized rows (no layout shift),
/// filling authors only for the matching active request.
/// Failed attribution keeps reserved rows, and results wait until any held text sweep ends.
#[test]
fn the_list_is_shown_before_who_wrote_each_file_is_read() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, repository) = coordinator_tree();
    let store = headless.mutator.chat_store.clone();
    let entry = &headless.mutator.chats[index].shared;
    let (base, base_branch) = (entry.base_oid.clone(), entry.base_branch.clone());
    let read = read_changed_files(
        ROOT.to_owned(),
        &headless.mutator.project_root,
        Some(&repository),
        &base,
        &base_branch,
        &[],
        Some(&store),
    )
    .unwrap();
    let mut list = read.panel;
    assert_eq!(
        list.authors,
        Some(ChangedFilesAuthors::Reading { request: 0 })
    );
    assert_eq!(list.lines_per_file(), 2);
    assert_eq!(
        changed_files_line_text(&list, list.first_line_of(0) + 1).as_deref(),
        Some("Reading who wrote this file…")
    );
    assert!(list
        .subtitle()
        .starts_with("Reading who wrote each file · "));
    let authors = read
        .authors
        .expect("a coordinator's card has writers to read");
    assert_eq!(authors.chats(), 4);
    let read_authors = authors.read();
    assert_eq!(
        read_authors.files().map(<[FileAuthors]>::len),
        Some(list.files.len())
    );

    headless.mutator.select_chat(index);
    list.authors = Some(ChangedFilesAuthors::Reading { request: 41 });
    headless.mutator.changed_files = Some(list.clone());
    headless
        .mutator
        .adopt_changed_files_authors(40, ROOT, read_authors.clone());
    headless
        .mutator
        .adopt_changed_files_authors(41, LEAF, read_authors.clone());
    assert_eq!(headless.mutator.changed_files, Some(list.clone()));
    let layout = headless.mutator.changed_files_card_layout();
    headless
        .mutator
        .adopt_changed_files_authors(41, ROOT, read_authors.clone());
    let filled = headless.mutator.changed_files.clone().unwrap();
    assert_eq!(filled.authors, Some(read_authors));
    assert_eq!(
        headless.mutator.changed_files_card_layout(),
        layout,
        "filling in the writers moves no row"
    );

    list.selection = Some(LineSelection::begin(TextPosition { line: 3, byte: 0 }));
    let selection = list.selection;
    headless.mutator.changed_files = Some(list.clone());
    headless.mutator.pointer_drag = Some(DragTarget::ChangedFilesText(Some(0)));
    headless.mutator.adopt_changed_files_authors(
        41,
        ROOT,
        ChangedFilesAuthors::Unavailable("the tree could not be read".to_owned()),
    );
    assert_eq!(
        headless.mutator.changed_files.as_ref().unwrap().authors,
        list.authors
    );
    assert!(headless
        .mutator
        .changed_files
        .as_ref()
        .unwrap()
        .pending_authors
        .is_some());
    // Make this a sweep so release cannot open a diff instead.
    headless
        .mutator
        .changed_files
        .as_mut()
        .unwrap()
        .selection
        .as_mut()
        .unwrap()
        .drag_to(TextPosition { line: 3, byte: 1 });
    let held = headless.mutator.changed_files.as_ref().unwrap().selection;
    headless.mutator.end_pointer_drag(true);
    let failed = headless.mutator.changed_files.clone().unwrap();
    assert_eq!(failed.lines_per_file(), 2);
    assert_eq!(failed.selection, held);
    assert_ne!(failed.selection, selection);
    assert!(failed.pending_authors.is_none());
    assert_eq!(headless.mutator.changed_files_card_layout(), layout);
    assert_eq!(
        changed_files_line_text(&failed, failed.first_line_of(0) + 1).as_deref(),
        Some("Who wrote each file could not be read")
    );
    assert!(failed
        .subtitle()
        .starts_with("Who wrote each file could not be read: the tree could not be read · "));
}

#[test]
fn unavailable_attribution_keeps_the_last_page_file_under_the_same_point_at_every_size() {
    seeddesk_test_seal::seal_test!();
    let original = seeddesk_ui::appearance::current();
    let (mut window, index, _) = coordinator_tree();
    let mut panel = read_card(&mut window, index);
    let sample = panel.files[0].clone();
    panel.files = (0..60)
        .map(|index| ChangedFile {
            path: format!("passage-{index:02}.txt"),
            ..sample.clone()
        })
        .collect();
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let mut appearance = original.clone();
        appearance.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(appearance);
        panel.authors = Some(ChangedFilesAuthors::Reading { request: 42 });
        panel.pending_authors = None;
        panel.scroll = usize::MAX;
        window.mutator.changed_files = Some(panel.clone());
        window.mutator.clamp_changed_files_scroll();
        let layout = window.mutator.changed_files_card_layout();
        let point = (
            f64::from(layout.list.x + 10),
            f64::from(layout.list.y + seeddesk_ui::appearance::metric(70)),
        );
        let before = window.mutator.resolve_click_target(point);
        assert!(matches!(before, Some(ClickTarget::ChangedFile(_))));
        let last_page = window.mutator.changed_files.as_ref().unwrap().scroll;
        assert_eq!(last_page + layout.visible_rows(), panel.files.len());
        window.mutator.adopt_changed_files_authors(
            42,
            ROOT,
            ChangedFilesAuthors::Unavailable("The attribution read failed".to_owned()),
        );
        assert_eq!(
            window.mutator.changed_files_card_layout(),
            layout,
            "{size:?}"
        );
        assert_eq!(
            window.mutator.changed_files.as_ref().unwrap().scroll,
            last_page
        );
        assert_eq!(
            window.mutator.resolve_click_target(point),
            before,
            "{size:?}"
        );
    }
    seeddesk_ui::appearance::adopt(original);
}

#[test]
fn an_unavailable_result_waits_for_a_real_text_sweep_and_preserves_its_exact_clipboard_passage() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = coordinator_tree();
    let mut panel = read_card(&mut window, index);
    panel.authors = Some(ChangedFilesAuthors::Reading { request: 43 });
    panel.scroll = 0;
    panel.selection = None;
    window.mutator.changed_files = Some(panel);
    window.focus();
    window.draw();
    let layout = window.mutator.changed_files_card_layout();
    let panel = window.mutator.changed_files.as_ref().unwrap();
    let line = changed_files_drawn_lines(&window.mutator.font, layout, panel)
        .into_iter()
        .find(|line| line.index == panel.first_line_of(0))
        .unwrap();
    let path = &line.cells[1];
    assert!(!path.drawn.is_empty());
    let y = f64::from(line.band.y + line.band.height / 2);
    let start = (f64::from(path.x), y);
    let end = (
        f64::from(path.x)
            + text_width(
                &window.mutator.font,
                &path.drawn,
                seeddesk_ui::appearance::text_pixels(path.size),
            ) as f64
            + 0.1,
        y,
    );
    let operation = window.mutator.workers.next_changed_files_operation_serial;
    window.press_and_hold(start);
    window.carry(start, end);
    assert!(matches!(
        window.mutator.pointer_drag,
        Some(DragTarget::ChangedFilesText(Some(0)))
    ));
    let selection = window
        .mutator
        .changed_files
        .as_ref()
        .unwrap()
        .selection
        .unwrap();
    assert!(!selection.is_empty());
    let expected = path.drawn.clone();
    window.mutator.adopt_changed_files_authors(
        43,
        ROOT,
        ChangedFilesAuthors::Unavailable("The held attribution read failed".to_owned()),
    );
    let held = window.mutator.changed_files.as_ref().unwrap();
    assert_eq!(
        held.authors,
        Some(ChangedFilesAuthors::Reading { request: 43 })
    );
    assert!(held.pending_authors.is_some());
    window.let_go(end);
    let released = window.mutator.changed_files.as_ref().unwrap();
    assert!(matches!(
        released.authors,
        Some(ChangedFilesAuthors::Unavailable(_))
    ));
    assert!(released.pending_authors.is_none());
    assert_eq!(released.selection, Some(selection));
    assert_eq!(released.lines_per_file(), 2);
    assert_eq!(
        window.mutator.workers.next_changed_files_operation_serial, operation,
        "releasing a text sweep must never request a diff window"
    );
    window.ctrl_key(Keysym::C);
    assert_eq!(
        window
            .mutator
            .owned_clipboard_text()
            .map(|text| text.as_str().to_owned()),
        Some(expected)
    );
}

/// Each card read leaves one journal line of numbers: the wait for the list,
/// where it went, and on a coordinator's card how long naming the writers
/// took. The safe journal keeps exactly those numbers and nothing beside them.
#[test]
fn a_card_read_leaves_one_journal_line_of_its_phases() {
    let mut timings = ChangedFilesTimings {
        queue: Duration::from_millis(2),
        range: Duration::from_millis(30),
        files: Duration::from_millis(5),
        authors: None,
        tree: Duration::from_millis(4),
    };
    assert_eq!(
        timings.journal_line(),
        "mutator_changed_files_read elapsed_ms=41 queue_ms=2 tree_ms=4 range_ms=30 files_ms=5\n"
    );
    timings.authors = Some(Duration::from_millis(120));
    let line = timings.journal_line();
    assert_eq!(
        line,
        "mutator_changed_files_read elapsed_ms=41 queue_ms=2 tree_ms=4 range_ms=30 files_ms=5 \
         authors_ms=120\n"
    );
    // A window older than the tree phase writes none, and its line still
    // reaches the safe journal.
    let older = "mutator_changed_files_read elapsed_ms=37 queue_ms=2 range_ms=30 files_ms=5";
    assert_eq!(
        crate::portals::safe_mutator_journal_message(older),
        Some((older.to_owned(), 6))
    );
    let with_content = format!("{} chat={ROOT} path=scripts/leaf.py", line.trim_end());
    assert_eq!(
        crate::portals::safe_mutator_journal_message(&with_content),
        Some((line.trim_end().to_owned(), 6))
    );
    for refused in [
        "mutator_changed_files_read elapsed_ms=37 queue_ms=2 range_ms=30",
        "mutator_changed_files_read elapsed_ms=37 queue_ms=2 queue_ms=3 range_ms=30 files_ms=5",
        "mutator_changed_files_read elapsed_ms=37 queue_ms=x range_ms=30 files_ms=5",
        "mutator_agent_ready elapsed_ms=2 queue_ms=1",
    ] {
        assert_eq!(
            crate::portals::safe_mutator_journal_message(refused),
            None,
            "{refused}"
        );
    }
}

/// Coordinator card must list the chat store at most once regardless of tree size or depth, and
/// writer attribution must not re-list it.
/// Each listing reads the entire store and every child record, so per-chat listings on trees of
/// hundreds caused multi-second card loads.
#[test]
fn a_coordinator_card_lists_the_chat_store_once() {
    seeddesk_test_seal::seal_test!();
    let (headless, index, repository) = coordinator_tree();
    let entry = &headless.mutator.chats[index].shared;
    let before = crate::COORDINATOR_CHILDREN_SCANS.get();
    let read = read_changed_files(
        ROOT.to_owned(),
        &headless.mutator.project_root,
        Some(&repository),
        &entry.base_oid,
        &entry.base_branch,
        &[],
        Some(&headless.mutator.chat_store),
    )
    .unwrap();
    assert_eq!(
        crate::COORDINATOR_CHILDREN_SCANS.get() - before,
        1,
        "the list finds the whole family in one listing"
    );
    let authors = read
        .authors
        .expect("a coordinator's card has writers to read");
    assert_eq!(authors.chats(), 4, "the family is followed two levels down");
    let read_authors = authors.read();
    assert!(read_authors.files().is_some(), "{read_authors:?}");
    assert_eq!(
        crate::COORDINATOR_CHILDREN_SCANS.get() - before,
        1,
        "following the tree for its writers lists the store no more"
    );
}

#[test]
fn card_read_and_writer_read_record_their_background_phases() {
    seeddesk_test_seal::seal_test!();
    let (headless, index, repository) = coordinator_tree();
    let entry = &headless.mutator.chats[index].shared;
    super::super::operation_performance::take(); // Discard the fixture's earlier work.
    let read = read_changed_files(
        ROOT.to_owned(),
        &headless.mutator.project_root,
        Some(&repository),
        &entry.base_oid,
        &entry.base_branch,
        &[],
        Some(&headless.mutator.chat_store),
    )
    .unwrap();
    let list = super::super::operation_performance::take().report();
    assert_eq!(list["changed_files_range"].as_ref().unwrap().count, 1);
    assert_eq!(list["changed_files_files"].as_ref().unwrap().count, 1);
    assert!(list["changed_files_authors"].is_none());
    let (authors, _) = super::super::changed_files::read_changed_files_authors(
        read.authors
            .expect("a coordinator's card has writers to read"),
    );
    assert_eq!(authors.files().unwrap().len(), read.panel.files.len());
    let writers = super::super::operation_performance::take().report();
    assert_eq!(writers["changed_files_authors"].as_ref().unwrap().count, 1);
    assert!(writers["changed_files_range"].is_none());
    assert!(writers["changed_files_files"].is_none());
}

/// Benchmark tree modeled on a reviewed coordinator branch: trusted root 83 sequentially merging
/// children untrusted chats, each with 3 commits (1 to the gate).
/// The store holds the records the card reads and checkout is the root's worktree.
struct WorkloadTree {
    _temporary: TempDir,
    canonical: PathBuf,
    store: ChatStore,
    _store_directory: TempDir,
    checkout: PathBuf,
    base: String,
}

fn workload_tree(children: usize) -> WorkloadTree {
    let (temporary, canonical) = test_repository();
    let (store_directory, store) = test_chat_store();
    let base = head_of(&canonical);
    let root_branch = branch(ROOT, 83);
    let checkout = temporary.path().join("chats");
    run_git(
        &canonical,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &root_branch,
            checkout.to_str().unwrap(),
            &base,
        ],
    );
    commit(&checkout, &[("src/root.rs", "// root\n")], "root");
    for child in 0..children {
        let identity = format!("{:032x}", 0x1000 + child);
        let number = 200 + child as u64;
        let name = branch(&identity, number);
        let start = head_of(&checkout);
        start_branch(&checkout, &name, &start);
        for step in 0..3 {
            let source = format!("src/child_{child}/part_{step}.rs");
            let harness = format!("scripts/child_{child}.py");
            let mut files = vec![(source.as_str(), "// part\n")];
            if step == 0 {
                files.push((harness.as_str(), "# harness\n"));
            }
            commit(&checkout, &files, "child work");
        }
        let reported = head_of(&checkout);
        run_git(&checkout, &["checkout", "-q", &root_branch]);
        run_git(
            &checkout,
            &["merge", "-q", "--no-ff", "-m", "Merge a child", &name],
        );
        record_child(
            &store,
            &created(
                &identity,
                number,
                untrusted_model(),
                &checkout,
                &root_branch,
                &start,
            ),
            ROOT,
            &start,
            &reported,
        );
    }
    drop(
        store
            .create_recorder(&created(
                ROOT,
                83,
                trusted_model(),
                &checkout,
                "main",
                &base,
            ))
            .unwrap(),
    );
    seed_coordinator(&store, ROOT, CoordinatorSetter::Person);
    WorkloadTree {
        _temporary: temporary,
        canonical,
        store,
        _store_directory: store_directory,
        checkout,
        base,
    }
}

fn report_phases(tree: &WorkloadTree, children: usize) {
    let git = crate::frontend::changed_files::CardGit::for_test(&tree.checkout);
    crate::frontend::changed_files::chat_work_with(&git, &tree.base, "main").unwrap();
    let (asked, remembered) = git.questions();
    eprintln!(
        "the list of a coordinator with {children} merged children asks the range rule {asked} questions, {remembered} answered from memory"
    );
    let read = read_changed_files(
        ROOT.to_owned(),
        &tree.canonical,
        Some(&tree.checkout),
        &tree.base,
        "main",
        &[],
        Some(&tree.store),
    )
    .unwrap();
    let started = seeddesk_core::clock::measurement();
    let authors = read.authors.expect("a coordinator's card").read();
    let elapsed = seeddesk_core::clock::measured_since(started);
    assert_eq!(authors.flagged(), children, "{authors:?}");
    eprintln!(
        "changes card of a coordinator with {children} merged children, {} files: tree {:?}, range {:?}, files {:?}, authors {elapsed:?}",
        read.panel.files.len(),
        read.timings.tree,
        read.timings.range,
        read.timings.files,
    );
}

/// Benchmarks reading a coordinator Changes card's file list (own line, child merges, and changed
/// paths).
/// Run in release mode with --ignored --nocapture benchmark_coordinator_changes_list, or via
/// catalog entry mutator.changes-card.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_coordinator_changes_list() {
    let children = 4 * support::scale();
    let tree = workload_tree(children);
    report_phases(&tree, children);
    support::measure(
        || {
            let read = read_changed_files(
                ROOT.to_owned(),
                &tree.canonical,
                Some(&tree.checkout),
                &tree.base,
                "main",
                &[],
                Some(&tree.store),
            )
            .unwrap();
            assert!(read.panel.files.len() > children * 3);
            read.panel.files.len() as u64
        },
        children,
    );
}

/// Benchmarks naming who wrote each file on a coordinator Changes card (tree, child lines, and
/// merged commits).
/// Run with --ignored --nocapture benchmark_coordinator_changes_authors, or via catalog entry
/// mutator.changes-card-authors.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_coordinator_changes_authors() {
    let children = 4 * support::scale();
    let tree = workload_tree(children);
    report_phases(&tree, children);
    support::measure(
        || {
            let read = read_changed_files(
                ROOT.to_owned(),
                &tree.canonical,
                Some(&tree.checkout),
                &tree.base,
                "main",
                &[],
                Some(&tree.store),
            )
            .unwrap();
            let authors = read.authors.expect("a coordinator's card").read();
            assert_eq!(authors.flagged(), children);
            authors.flagged() as u64
        },
        children,
    );
}

/// Every Git query spawns a sandboxed process, and the range rule repeats the same queries across
/// each merged side while tracing merges.
/// One card read must ask each Git range question once and answer repeats from memory.
#[test]
fn a_card_read_asks_git_each_range_question_once() {
    let tree = workload_tree(3);
    let git = crate::frontend::changed_files::CardGit::for_test(&tree.checkout);
    let work = crate::frontend::changed_files::chat_work_with(&git, &tree.base, "main").unwrap();
    assert_eq!(work.commits.iter().filter(|commit| commit.merge).count(), 3);
    let (asked, remembered) = git.questions();
    assert!(
        remembered > 0 && remembered * 2 >= asked,
        "{remembered} of {asked} questions answered from memory"
    );
}

#[test]
fn authors_worker_keeps_only_the_latest_interested_card_and_stops_stale_reads() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, repository) = coordinator_tree();
    headless.mutator.active_chat = Some(index);
    let worker = super::super::changed_files::AuthorsWorker::new();
    headless.mutator.workers.changed_files_authors = worker.clone();
    let make_read = |headless: &HeadlessMutator| {
        let entry = &headless.mutator.chats[index].shared;
        read_changed_files(
            ROOT.into(),
            &headless.mutator.project_root,
            Some(&repository),
            &entry.base_oid,
            &entry.base_branch,
            &[],
            Some(&headless.mutator.chat_store),
        )
        .unwrap()
    };
    let mut read = make_read(&headless);
    worker.want(ROOT, 1);
    worker.submit(1, ROOT.into(), read.authors.take().unwrap(), read.timings);
    let running_a = worker.take_next().unwrap(); // Manually hold A before its next Git command.
    assert_eq!(running_a.serial, 1);
    for serial in 2..=4 {
        headless.mutator.close_changed_files();
        let mut next = make_read(&headless);
        worker.want(ROOT, serial);
        worker.submit(
            serial,
            ROOT.into(),
            next.authors.take().unwrap(),
            next.timings,
        );
        next.panel.authors = Some(ChangedFilesAuthors::Reading { request: serial });
        headless.mutator.changed_files = Some(next.panel);
    }
    // List/diff work remains independent of the occupied attribution slot.
    let diff = super::super::changed_files::changed_file_diff(
        &repository,
        &headless.mutator.chats[index].shared.base_oid,
        &headless.mutator.changed_files.as_ref().unwrap().files[0],
    )
    .unwrap();
    assert!(!diff.is_empty());
    assert!(
        running_a.run().is_none(),
        "A stops at its next command after losing interest"
    );
    let running_d = worker.take_next().unwrap();
    assert_eq!(running_d.serial, 4);
    assert!(
        worker.take_next().is_none(),
        "B and C snapshots were replaced"
    );
    worker.publish_result(running_d.run().unwrap());
    headless.mutator.poll_changed_files_operations();
    assert!(matches!(
        headless.mutator.changed_files.as_ref().unwrap().authors,
        Some(ChangedFilesAuthors::Read(_))
    ));

    // Close while List is pending, then reopen that same serial. Its later
    // authorship submission uses the renewed interest rather than the old flag.
    worker.want(ROOT, 5);
    headless.mutator.close_changed_files();
    worker.want(ROOT, 5);
    let mut reopened = make_read(&headless);
    worker.submit(
        5,
        ROOT.into(),
        reopened.authors.take().unwrap(),
        reopened.timings,
    );
    assert!(worker.take_next().unwrap().run().is_some());
    let executor = worker.executor();
    headless.mutator.workers.changed_files_authors =
        super::super::changed_files::AuthorsWorker::new();
    drop(worker);
    let (next, connected) = executor();
    assert!(
        next.is_none() && !connected,
        "the disconnected worker ends without another read"
    );
}

#[test]
fn provider_handover_history_keeps_harness_authorship_conservative() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index, _repository) = coordinator_tree();
    let trusted = trusted_model();
    let mut recorder = headless.mutator.chat_store.open_recorder(MIDDLE).unwrap();
    recorder
        .record(&TranscriptRecord::Mixed { from: trusted })
        .unwrap();
    drop(recorder);
    let card = read_card(&mut headless, index);
    let middle = written(&card, "scripts/middle.py");
    assert!(middle.flagged);
    assert!(middle.chains.contains("chat 101 (several models)"));
    let ordinary = written(&card, "src/root.rs");
    assert!(!ordinary.flagged);
    let mut recorder = headless.mutator.chat_store.open_recorder(MIDDLE).unwrap();
    recorder
        .record(&TranscriptRecord::Solo {
            model: trusted,
            fed: 0,
        })
        .unwrap();
    drop(recorder);
    let card = read_card(&mut headless, index);
    assert!(written(&card, "scripts/middle.py").flagged);
    assert!(written(&card, "scripts/middle.py")
        .chains
        .contains("several models"));
}

#[test]
fn pre_input_retarget_replaces_the_picker_author_and_post_input_retarget_is_unknown() {
    seeddesk_test_seal::seal_test!();
    for after_input in [false, true] {
        let (mut headless, index, _repository) = coordinator_tree();
        let from = untrusted_model();
        let to = trusted_model();
        let mut recorder = headless.mutator.chat_store.open_recorder(LEAF).unwrap();
        if after_input {
            recorder
                .record(&test_user_record(
                    None,
                    "The old provider received input",
                    None,
                ))
                .unwrap();
        }
        recorder
            .record(&TranscriptRecord::Retargeted {
                item: format!(
                    "{}retarget",
                    submitted_item_prefix("11111111-1111-1111-1111-111111111111")
                ),
                from: ChatAgent::chosen(from),
                to: ChatAgent::chosen(to),
            })
            .unwrap();
        drop(recorder);
        let card = read_card(&mut headless, index);
        let author = written(&card, "scripts/leaf.py");
        assert_eq!(author.flagged, after_input);
        let expected = if after_input {
            "chat 135 (model unknown)".to_owned()
        } else {
            named(135, to)
        };
        assert!(author.chains.contains(&expected));
        if !after_input {
            assert!(!author.chains.contains(&named(135, from)));
        }
    }
}
