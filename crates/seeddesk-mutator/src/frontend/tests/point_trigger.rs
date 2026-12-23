//! Tests the Point at… trigger over the window's real socket (naming, popup withdrawal, held-back
//! press). The broker-side guarantee that the press reaches no other program, focus, or menu is
//! tested in the broker's headless session tests.

use super::*;
use crate::frontend::headless::HeadlessMutator;

fn point_button(window: &HeadlessMutator) -> Area {
    window
        .mutator
        .widget_target_geometry(
            ClickTarget::PointAtWidget,
            (0.0, 0.0),
            window.mutator.width as i32,
            window.mutator.height as i32,
        )
        .2
}

#[test]
fn the_point_control_is_declared_as_the_press_trigger_that_starts_the_pick() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000301");
    window.mutator.select_chat(chat);
    let button = point_button(&window);
    let declared = (button.x, button.y, button.width, button.height);
    assert_eq!(window.press_trigger_declarations(), [declared]);
    window.mutator.frames.invalidate();
    assert_eq!(
        window.press_trigger_declarations(),
        [declared],
        "a frame that left the control where it was redeclared it"
    );

    // The archive question covers the whole window, the header included: a
    // press there is the question's, so the trigger is withdrawn while it
    // stands and named again once it is gone.
    window.mutator.window_question = Some(WindowQuestion::Archive(ArchiveConfirmation {
        scroll: 0,
        chats: vec![crate::ConcernedChat {
            chat: window.mutator.chats[chat].identity().to_owned(),
            title: window.mutator.chats[chat].chat.title(),
            concerns: vec![ArchiveConcern::Working],
            keeps_worktree: false,
        }],
    }));
    window.mutator.frames.invalidate();
    assert_eq!(
        window.press_trigger_declarations(),
        [declared, (0, 0, 0, 0)]
    );
    window.mutator.window_question = None;
    window.mutator.frames.invalidate();
    assert_eq!(
        window.press_trigger_declarations(),
        [declared, (0, 0, 0, 0), declared]
    );

    assert!(window.mutator.widget_pick.is_none());
    window.press_trigger();
    assert!(
        window.mutator.widget_pick.is_some(),
        "the held-back press did not start a pick"
    );
    let first = window.mutator.widget_pick.clone();
    window.press_trigger();
    assert_eq!(
        window.mutator.widget_pick, first,
        "another press replaced the live pick"
    );
}
