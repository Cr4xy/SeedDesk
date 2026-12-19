//! Exercise document drain assertions through the real native host exit path.
fn finish() -> ! {
    crate::shell::finish("document-exit-test", Ok(()))
}
#[test]
fn process_exit_finishes_a_save_issued_before_discard_and_close() {
    crate::document::test_support::process_exit_finishes_a_save_issued_before_discard_and_close_case(finish);
}
#[test]
fn process_exit_drains_recent_changes_while_a_question_still_holds_its_source() {
    crate::document::test_support::process_exit_drains_recent_changes_while_a_question_still_holds_its_source_case(finish);
}
#[test]
fn process_exit_executes_a_clear_issued_just_before_close() {
    crate::document::test_support::process_exit_executes_a_clear_issued_just_before_close_case(
        finish,
    );
}
