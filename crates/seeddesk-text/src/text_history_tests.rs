use super::{EditKind::*, EditRun};

#[test]
fn typing_groups_words_and_bounds_long_unicode_runs() {
    let mut run = EditRun::default();
    let mut caret = 0;
    let mut checkpoints = Vec::new();
    for character in "hello world ".chars() {
        let starts = run.starts_step(Typing, caret, false, character);
        if starts {
            checkpoints.push(caret);
        }
        caret += character.len_utf8();
        run.record(Typing, caret, character, starts);
    }
    assert_eq!(checkpoints, [0, 6]);

    run.end();
    for i in 0..61 {
        let starts = run.starts_step(Typing, i * 2, false, 'é');
        assert_eq!(starts, i == 0 || i == 60);
        run.record(Typing, (i + 1) * 2, 'é', starts);
    }
}

#[test]
fn movement_selection_direction_and_explicit_actions_break_runs() {
    let mut run = EditRun::default();
    run.record(Typing, 1, 'a', true);
    assert!(!run.starts_step(Typing, 1, false, 'b'));
    assert!(run.starts_step(Typing, 0, false, 'b'));
    assert!(run.starts_step(Typing, 1, true, 'b'));
    assert!(run.starts_step(Backspace, 1, false, 'a'));
    run.record(Backspace, 0, 'a', true);
    assert!(run.starts_step(Delete, 0, false, 'b'));
    assert!(run.starts_step(Backspace, 0, false, ' '));
    run.end();
    assert!(run.starts_step(Backspace, 0, false, 'b'));
}
