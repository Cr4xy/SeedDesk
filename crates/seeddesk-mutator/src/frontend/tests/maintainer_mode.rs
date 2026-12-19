//! Maintainer Mode: off by default, when the sidebar shows none of Review PR…,
//! Harness wishlist, Flake hunt and Release Gate and gives their room to what
//! stands beside them, and never turned off under work only they can show.

use super::*;
use crate::frontend::headless::HeadlessMutator;

const MAINTAINER_TARGETS: [ClickTarget; 4] = [
    ClickTarget::ReviewPrButton,
    ClickTarget::HarnessWishlist,
    ClickTarget::FlakeHuntRow,
    ClickTarget::ReleaseGateRow,
];

fn sidebar_targets(headless: &HeadlessMutator) -> Vec<ClickTarget> {
    let mut targets = Vec::new();
    for y in (0..headless.mutator.height).step_by(4) {
        for x in (0..headless.mutator.sidebar_width).step_by(4) {
            if let Some(target) = headless
                .mutator
                .resolve_click_target((f64::from(x) + 0.5, f64::from(y) + 0.5))
            {
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
    }
    targets
}

fn press_maintainer_switch(headless: &mut HeadlessMutator) {
    headless.mutator.select_settings();
    headless.settle_filesystem();
    headless
        .mutator
        .toggle_general_switch(crate::SettingId::MaintainerMode);
    headless.settle_filesystem();
}

fn saved(headless: &HeadlessMutator) -> bool {
    headless
        .mutator
        .settings_store
        .load()
        .unwrap()
        .maintainer_mode
}

fn hunt(status: crate::flake_hunt::HuntStatus) -> crate::flake_hunt::HuntView {
    crate::flake_hunt::HuntView {
        status,
        state: None,
        reports: Vec::new(),
        claims: Vec::new(),
        supervisor_alive: false,
        chats: std::collections::BTreeMap::new(),
    }
}

#[test]
fn the_sidebar_shows_the_maintenance_buttons_only_in_maintainer_mode() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    headless.focus();
    for (width, height) in [(1280, 800), (640, 480)] {
        headless.resize(width, height);
        let targets = sidebar_targets(&headless);
        for target in MAINTAINER_TARGETS {
            assert!(!targets.contains(&target), "{height}: {target:?}");
        }
        for target in [
            ClickTarget::NewChat,
            ClickTarget::NewApp,
            ClickTarget::TestJobs,
            ClickTarget::MergeManager,
            ClickTarget::ArchiveToggle,
        ] {
            assert!(targets.contains(&target), "{height}: {target:?}");
        }
        headless.keep_frame(&format!("off-{height}"));
        assert_eq!(headless.mutator.last_render_error, None);
    }
    headless.turn_on_maintainer_mode();
    for (width, height) in [(640, 480), (1280, 800)] {
        headless.resize(width, height);
        let targets = sidebar_targets(&headless);
        for target in MAINTAINER_TARGETS {
            assert!(targets.contains(&target), "{height}: {target:?}");
        }
        headless.keep_frame(&format!("on-{height}"));
    }
}

/// Without its buttons the sidebar closes up: what stood beside one takes its
/// whole row, the pinned rows shrink to Merge Manager's and Archive's, and the
/// chat list reaches down to them.
#[test]
fn the_sidebar_closes_up_around_the_missing_buttons() {
    seeddesk_test_seal::seal_test!();
    let sidebar = DEFAULT_SIDEBAR_WIDTH;
    let whole = crate::new_chat_button_area(sidebar);
    for area in [
        crate::new_app_button_area(sidebar),
        crate::test_jobs_button_area(sidebar, false),
    ] {
        assert_eq!((area.x, area.width), (whole.x, whole.width));
    }
    for height in [480_u32, 539, 540, 720, 1080] {
        let archive = crate::archive_toggle_area(sidebar, height, false);
        let manager = crate::merge_manager_button_area(sidebar, height, false);
        for area in [archive, manager] {
            assert_eq!((area.x, area.width), (whole.x, whole.width), "{height}");
        }
        assert!(manager.y + manager.height <= archive.y, "{height}");
        for rows in [0, 1, Backend::ALL.len()] {
            let usage = crate::usage_panel_area_for_rows(sidebar, height, rows, false);
            assert!(usage.y + usage.height <= manager.y, "{height}");
            let capacity = crate::sidebar_chat_capacity(
                crate::usage_adjusted_height(height, rows, false),
                false,
            );
            assert!(
                capacity
                    >= crate::sidebar_chat_capacity(
                        crate::usage_adjusted_height(height, rows, true),
                        false
                    ),
                "{height}"
            );
            let stride = crate::chat_row_height() + CHAT_ROW_GAP;
            let bottom = crate::chat_list_top(false) + i32::try_from(capacity).unwrap() * stride
                - CHAT_ROW_GAP;
            if capacity > 0 {
                assert!(bottom <= usage.y, "{height} {rows}: the list stays above");
            }
        }
    }
    let gained =
        crate::usage_adjusted_height(1080, 0, false) - crate::usage_adjusted_height(1080, 0, true);
    assert!(i32::try_from(gained).unwrap() >= crate::manager_row_height());
}

#[test]
fn maintainer_mode_stays_on_while_only_it_can_show_running_work() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    headless.focus();
    // Turning it on is never refused, whatever runs.
    headless.mutator.flake_hunt_view = Some(hunt(crate::flake_hunt::HuntStatus::Running));
    press_maintainer_switch(&mut headless);
    assert!(saved(&headless));
    let row = crate::general_row(crate::SettingId::MaintainerMode);
    assert_eq!(
        row.unavailable_reason(&headless.mutator.settings),
        Some("settings.maintainer.flake_hunt")
    );
    headless.keep_frame("refused");
    press_maintainer_switch(&mut headless);
    assert!(saved(&headless) && headless.mutator.settings.maintainer_mode);

    headless.mutator.flake_hunt_view = Some(hunt(crate::flake_hunt::HuntStatus::Stopped));
    press_maintainer_switch(&mut headless);
    assert!(!saved(&headless) && !headless.mutator.settings.maintainer_mode);
    assert_eq!(row.unavailable_reason(&headless.mutator.settings), None);
}

type Page = (&'static str, fn(&mut Mutator), fn(&Mutator) -> bool);

/// Another window turning the mode off closes the pages here too.
#[test]
fn turning_maintainer_mode_off_closes_the_pages_it_hides() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    headless.focus();
    let opens: [Page; 4] = [
        (
            "wishlist",
            |window| window.open_wishlist(),
            |window| window.wishlist.is_some(),
        ),
        (
            "flake hunt",
            |window| window.open_flake_hunt(),
            |window| window.flake_hunt.is_some(),
        ),
        (
            "Release Gate",
            |window| window.open_release_gate(),
            |window| window.release_gate_open,
        ),
        (
            "Review PR…",
            |window| window.open_review_pr_dialog(),
            |window| window.review_pr.is_some(),
        ),
    ];
    for (what, open, is_open) in opens {
        headless.turn_on_maintainer_mode();
        open(&mut headless.mutator);
        headless.settle_filesystem();
        assert!(is_open(&headless.mutator), "{what}");
        headless
            .mutator
            .settings_store
            .set_maintainer_mode(false)
            .unwrap();
        headless.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
        headless.mutator.poll_shared_settings();
        headless.settle_filesystem();
        assert!(!is_open(&headless.mutator), "{what}");
    }
}

/// Outside the mode a wishlist reference pasted into a message stays the words
/// it is, so no agent is handed an entry.
#[test]
fn a_wishlist_reference_pasted_outside_maintainer_mode_stays_text() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    headless.focus();
    let entry = crate::harness_wishlist::WishlistStore::open(
        &headless.mutator.chat_store.shared_state_directory,
    )
    .unwrap()
    .add(
        crate::harness_wishlist::Contributor::chat(&"c".repeat(32)),
        "Inspect fixture setup",
        "P",
        "I",
        "B",
    )
    .unwrap();
    let chat = headless.store_chat("0000000000000000000000000000c0de");
    headless.mutator.select_chat(chat);
    let identity = headless.mutator.chats[chat].identity().to_owned();
    let reference = format!("seeddesk-wishlist:{}", entry.id);
    headless.mutator.deliver_paste(&identity, &reference);
    headless.settle_filesystem();
    let draft = &headless.mutator.chats[chat].chat;
    assert!(draft.pictures.is_empty());
    assert_eq!(draft.input.text(), reference);
}
