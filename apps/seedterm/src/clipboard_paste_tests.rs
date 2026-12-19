use super::*;
use crate::test_support::{fill_scrollback, paste_request, test_window};

#[test]
fn clipboard_read_completion_is_admitted_only_while_the_original_tab_stayed_on_show() {
    // None: the tab never left the screen. Some(back): another tab was shown
    // before the text arrived, and the first one was or was not shown again.
    for hidden in [None, Some(false), Some(true)] {
        let mut window = test_window();
        window.key(Keysym::Escape);
        let now = window.now();
        window.with(|terminal, desk| {
            let pane = &mut terminal.panes[0];
            fill_scrollback(&mut pane.app, 100, "history\r\n");
            pane.app.tabs[0].screen.scroll_view(5);
            let owner = pane.window;
            let destination = paste_request(&mut pane.app);
            assert!(desk.clipboard().copy("delayed input".into()));
            terminal.request_paste(desk, owner, destination);
            // Exercise the actual clipboard read, then hold its completed
            // receipt at the application callback boundary without a clock race.
            desk.clipboard().poll(now);
            let receipt = desk
                .clipboard()
                .take_pasted()
                .expect("completed clipboard read");
            assert_eq!(receipt.as_ref().unwrap().bytes, b"delayed input");
            if let Some(back) = hidden {
                terminal.panes[0].app.open_detached_tab();
                if back {
                    terminal.panes[0].app.select_tab(0);
                }
            }
            terminal.paste(receipt);
            assert_eq!(
                terminal.panes[0].app.tabs[0].screen.at_bottom(),
                hidden.is_none()
            );
            assert_eq!(
                terminal.panes[0].app.active,
                usize::from(hidden == Some(false))
            );
        });
    }
}

#[test]
fn a_late_clipboard_failure_is_reported_only_where_the_paste_still_belongs() {
    for hidden in [false, true] {
        let mut window = test_window();
        window.key(Keysym::Escape);
        window.with(|terminal, desk| {
            let pane = &mut terminal.panes[0];
            let owner = pane.window;
            let destination = paste_request(&mut pane.app);
            assert!(desk.clipboard().copy("delayed input".into()));
            terminal.request_paste(desk, owner, destination);
            if hidden {
                terminal.panes[0].app.open_detached_tab();
                terminal.panes[0].app.select_tab(0);
            }
            terminal.paste(Err(PasteFailure::Unreadable));
            assert_eq!(terminal.panes[0].app.status.is_trouble(), !hidden);
        });
    }
}
