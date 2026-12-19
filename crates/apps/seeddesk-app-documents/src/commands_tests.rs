use super::*;
use crate::icon::Common;
use crate::keys::Key;
#[test]
fn a_document_question_owns_keys_that_the_covered_app_also_declares() {
    use crate::document::{Autosave, Flow, Kind, Recent, Step};
    let directory = crate::test_support::Directory::new("command-question");
    let mut flow: Flow<()> = Flow::keeping(
        Kind::new(
            "Editor",
            "text",
            crate::files::Filter::named("Text", ["txt"]),
            "editor",
        ),
        Recent::at(directory.join("recent.json")),
        Autosave::in_directory(None),
    );
    flow.changed(std::time::Instant::now());
    assert_eq!(flow.close(), Step::Nothing);
    let background = Table::new([
        Command::new(1, "Edit", Common::New).shortcut(Shortcut::named(Key::Enter)),
        Command::new(2, "Clear", Common::Delete).shortcut(Shortcut::named(Key::Escape)),
    ]);
    let table = document(background, &flow);
    let (enter, symbol) = press(Key::Enter, None, Default::default());
    let save = table.matching(&enter, symbol).unwrap();
    assert_eq!(save.name, "Save");
    assert_eq!(save.action, DOCUMENT_COMMAND_START + 2);
    let (escape, symbol) = press(Key::Escape, None, Default::default());
    assert_eq!(table.matching(&escape, symbol).unwrap().name, "Cancel");
    assert!(!table.get(1).unwrap().enabled);
    assert!(!table.get(2).unwrap().enabled);
    assert_eq!(
        flow.window_command(DOCUMENT_COMMAND_START + 1),
        Some(Step::Nothing)
    );
    assert!(!flow.standing());
}
