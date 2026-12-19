use seeddesk_control_ui::Model;
use seeddesk_settings_ui::test_support::form_helpers::{self, press};

use super::super::controller::Controller;
use super::super::Installations;
use super::StandIn;

fn three_saved_builds() -> String {
    let entry = |id: char, started: &str, build: &str, subject: &str, acceptance: &str| {
        serde_json::json!({
            "saved_build_id": id.to_string().repeat(64),
            "root_state_id": "e".repeat(64),
            "first_ran_at": started,
            "last_ran_at": started,
            "build_id": build,
            "commit_subject": subject,
            "acceptance": acceptance,
            "is_active": id == 'b',
            "is_pinned_loaded": false,
            "requires_root_switch": false,
            "root_state_available": true,
            "root_state_pending": false,
            "root_state_unverified": false,
            "in_live_session": true,
            "live_restart_supported": true,
            "spoken_login_contracts": [1, 2],
        })
    };
    serde_json::json!({
        "version": 1,
        "root_state_pending": false,
        "root_state_unverified": false,
        "in_live_session": true,
        "saved_builds": [
            entry('a', "2026-12-20T09:15:00Z", "abc1234", "Theme Berghütte", "gated"),
            entry('b', "2026-12-23T18:20:00Z", "def5678", "Calmer notifications", "gated"),
            entry('c', "2026-12-23T19:05:00Z", "0f1e2d3-dirty", "Try a larger bar", "dirty"),
        ],
    })
    .to_string()
}

fn recorded_page(answer: String) -> Installations {
    let stand_in = StandIn::answering(answer.into_bytes());
    Installations::with_controller(Controller::with_start(Box::new(move |operation| {
        Ok(stand_in.start(&operation))
    })))
}

fn labels(page: &Installations) -> Vec<(String, String)> {
    page.view()
        .rows
        .into_iter()
        .map(|row| (row.id, row.label))
        .collect()
}

#[test]
fn a_recording_lists_its_saved_builds_newest_first_and_load_asks_for_confirmation() {
    let mut page = recorded_page(three_saved_builds());
    page.refresh();
    // The list is answered on the window's loop: it is there in the frame
    // that asked for it, and nothing is left to wait for.
    assert_eq!(page.refresh_within(), None);
    let view = page.view();
    assert_eq!(view.notice, None, "no helper is missing in a recording");

    let headings: Vec<String> = labels(&page)
        .into_iter()
        .filter(|(id, _)| id.ends_with(":heading"))
        .map(|(_, label)| label)
        .collect();
    assert_eq!(
        headings,
        [
            "2026-12-23T19:05:00Z · Local changes",
            "2026-12-23T18:20:00Z · Active · Tested",
            "2026-12-20T09:15:00Z · Tested",
        ],
        "the page sorts the helper's answer newest first"
    );
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    assert_eq!(
        form_helpers::row_label(&view, &format!("saved_build:{a}:details")),
        "Last booted: 2026-12-20T09:15:00Z · Build: abc1234 · Theme Berghütte"
    );
    assert!(
        !view
            .rows
            .iter()
            .any(|row| row.id == format!("saved_build:{b}:load")),
        "the active build has nothing to load"
    );

    let load = format!("saved_build:{a}:load");
    assert_eq!(form_helpers::row_label(&view, &load), "Load abc1234");
    let ask = form_helpers::require_row(&view, &load)
        .action_id
        .clone()
        .expect("Load has an action");
    press(&mut page, &ask);
    let view = page.view();
    assert_eq!(
        form_helpers::row_label(&view, &format!("saved_build:{a}:confirm:note")),
        "Loading this build will restart SeedDesk and close all open applications. \
         Your source code, Git history, and personal data stay untouched."
    );
    let confirm = format!("saved_build:{a}:confirm:go");
    assert_eq!(
        form_helpers::row_label(&view, &confirm),
        "Confirm loading abc1234"
    );

    // Confirming starts the load, which a live login ends by restarting
    // SeedDesk; a recording restarts nothing, so it stays under way.
    let go = form_helpers::require_row(&view, &confirm)
        .action_id
        .clone()
        .expect("Confirm has an action");
    press(&mut page, &go);
    for _ in 0..3 {
        page.refresh();
        assert_eq!(
            form_helpers::row_label(&page.view(), "progress:what"),
            "Loading the selected build…"
        );
        assert!(page.refresh_within().is_some());
        assert_eq!(page.view().notice, None);
    }
}

#[test]
fn an_answer_the_page_cannot_read_shows_as_the_helpers_would() {
    let mut page = recorded_page("{\"version\":2}".into());
    page.refresh();
    assert_eq!(
        page.view().notice.as_deref(),
        Some("The saved-build helper returned output that Settings could not read.")
    );
}
