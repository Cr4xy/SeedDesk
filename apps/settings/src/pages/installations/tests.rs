use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::regional::Language;
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_app_window::shell::{self as window_shell};
use seeddesk_control_ui::Model;
use seeddesk_settings_ui::test_support::{
    form_helpers::{self, edit, press},
    with_language,
};
use seeddesk_wait::Shared;

use super::backend::{decode_tail_utf8, HostService, Service};
use super::controller::{run_operation, Controller, Job, Outcome};
use super::model::{
    parse_list_json, sanitize_multiline_tail, Acceptance, Failure, SavedBuildEntry, Snapshot,
    StatusMessage, MAX_DETAIL_BYTES, MAX_DETAIL_LINES,
};
use super::Installations;

#[track_caller]
fn write_script(dir: &Directory, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    seeddesk_atomic_file::write(&path, body.as_bytes()).expect("write helper script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod helper script");
    path
}

fn saved_build(id_hex_char: char, first_ran_at: &str, last_ran_at: &str) -> SavedBuildEntry {
    SavedBuildEntry {
        saved_build_id: id_hex_char.to_string().repeat(64),
        root_state_id: "a".repeat(64),
        first_ran_at: first_ran_at.to_owned(),
        last_ran_at: last_ran_at.to_owned(),
        build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        commit_subject: "fix: saved build feature".to_owned(),
        acceptance: Acceptance::Gated,
        is_active: false,
        is_pinned_loaded: false,
        requires_root_switch: false,
        root_state_available: true,
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        live_restart_supported: true,
        spoken_login_contracts: vec![1],
    }
}

struct Done(Outcome);
impl Job for Done {
    fn is_finished(&self) -> bool {
        true
    }
    fn join(self: Box<Self>) -> Outcome {
        self.0
    }
}

type LoadCalls = Arc<Mutex<Vec<(String, bool)>>>;
type SnapshotQueue = Arc<Mutex<VecDeque<Result<Snapshot, Failure>>>>;

struct QueuedService {
    snapshots: SnapshotQueue,
    fallback_snapshot: Result<Snapshot, Failure>,
    load_result: Result<StatusMessage, Failure>,
    loaded: LoadCalls,
}

impl Service for QueuedService {
    fn list(&mut self) -> Result<Snapshot, Failure> {
        let next = self.snapshots.lock().unwrap().pop_front();
        next.unwrap_or_else(|| self.fallback_snapshot.clone())
    }
    fn load(
        &mut self,
        saved_build_id: &str,
        requires_root_switch: bool,
    ) -> Result<StatusMessage, Failure> {
        self.loaded
            .lock()
            .unwrap()
            .push((saved_build_id.to_owned(), requires_root_switch));
        self.load_result.clone()
    }
}

fn page_with(
    snapshot: Result<Snapshot, Failure>,
    load_result: Result<StatusMessage, Failure>,
) -> (Installations, LoadCalls) {
    page_with_sequence(vec![snapshot.clone()], snapshot, load_result)
}

fn page_with_sequence(
    snapshots: Vec<Result<Snapshot, Failure>>,
    fallback_snapshot: Result<Snapshot, Failure>,
    load_result: Result<StatusMessage, Failure>,
) -> (Installations, LoadCalls) {
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(VecDeque::from(snapshots)));
    let record = Arc::clone(&loaded);
    let controller = Controller::with_start(Box::new(move |operation| {
        let mut fake = QueuedService {
            snapshots: Arc::clone(&queue),
            fallback_snapshot: fallback_snapshot.clone(),
            load_result: load_result.clone(),
            loaded: Arc::clone(&record),
        };
        Ok(Box::new(Done(run_operation(&operation, &mut fake))) as Box<dyn Job>)
    }));
    (Installations::with_controller(controller), loaded)
}

fn settle(page: &mut Installations) {
    page.refresh();
    assert_eq!(page.refresh_within(), None);
}

#[track_caller]
fn action_of(page: &Installations, row_id: &str) -> String {
    form_helpers::require_row(&page.view(), row_id)
        .action_id
        .clone()
        .unwrap_or_else(|| panic!("row {row_id} has no action"))
}

#[track_caller]
fn row_label(page: &Installations, row_id: &str) -> String {
    form_helpers::row_label(&page.view(), row_id).to_owned()
}

#[test]
fn parse_list_json_validates_schema_bounds_uniqueness_and_forward_compat() {
    let older = "a".repeat(64);
    let newer = "b".repeat(64);
    let root_id = "c".repeat(64);
    let json = serde_json::json!({
        "version": 1,
        "root_state_pending": false,
        "root_state_unverified": false,
        "in_live_session": true,
        "future_additive_flag": true,
        "saved_builds": [
            {
                "saved_build_id": older,
                "root_state_id": "",
                "first_ran_at": "2026-11-28T10:00:00Z",
                "last_ran_at": "2026-11-28T10:00:00Z",
                "build_id": "0123456789abcdef0123456789abcdef01234567",
                "commit_subject": "older",
                "acceptance": "ungated",
                "is_active": false,
                "is_pinned_loaded": false,
                "requires_root_switch": false,
                "root_state_available": true,
                "root_state_pending": false,
                "root_state_unverified": false,
                "in_live_session": true,
                "live_restart_supported": true,
                "spoken_login_contracts": [1],
                "future_saved_build_field": "ignored"
            },
            {
                "saved_build_id": newer,
                "root_state_id": root_id,
                "first_ran_at": "2026-11-29T01:00:00Z",
                "last_ran_at": "2026-11-29T02:00:00Z",
                "build_id": "fedcba9876543210fedcba9876543210fedcba98",
                "commit_subject": "newer",
                "acceptance": "gated",
                "is_active": true,
                "is_pinned_loaded": true,
                "requires_root_switch": false,
                "root_state_available": true,
                "root_state_pending": false,
                "root_state_unverified": false,
                "in_live_session": true,
                "live_restart_supported": true,
                "spoken_login_contracts": [1]
            }
        ]
    });
    let parsed = parse_list_json(json.to_string().as_bytes()).unwrap();
    assert_eq!(parsed.saved_builds.len(), 2);
    assert_eq!(parsed.saved_builds[0].saved_build_id, newer);
    assert_eq!(parsed.saved_builds[1].saved_build_id, older);
    assert_eq!(parsed.saved_builds[1].root_state_id, "");

    let empty_json = serde_json::json!({
        "version": 1,
        "root_state_pending": false,
        "root_state_unverified": false,
        "in_live_session": false,
        "saved_builds": []
    });
    let empty = parse_list_json(empty_json.to_string().as_bytes()).unwrap();
    assert!(empty.saved_builds.is_empty());

    // Future additive acceptance values degrade cleanly to Acceptance::Unknown.
    let future_acceptance = json.to_string().replace(
        "\"acceptance\":\"ungated\"",
        "\"acceptance\":\"future_tier\"",
    );
    let parsed_future = parse_list_json(future_acceptance.as_bytes()).unwrap();
    assert_eq!(
        parsed_future.saved_builds[1].acceptance,
        Acceptance::Unknown
    );

    let many_saved_builds: Vec<_> = (0..12_u32)
        .map(|i| {
            serde_json::json!({
                "saved_build_id": format!("{i:064x}"),
                "root_state_id": "",
                "first_ran_at": format!("2026-11-{:02}T00:00:00Z", i + 1),
                "last_ran_at": format!("2026-11-{:02}T00:00:00Z", i + 1),
                "build_id": format!("{i:040x}"),
                "commit_subject": format!("saved build {i}"),
                "acceptance": "gated",
                "is_active": false,
                "is_pinned_loaded": false,
                "requires_root_switch": false,
                "root_state_available": true,
                "root_state_pending": false,
                "root_state_unverified": false,
                "in_live_session": true,
                "live_restart_supported": true,
                "spoken_login_contracts": [1]
            })
        })
        .collect();
    let many_json = serde_json::json!({
        "version": 1,
        "root_state_pending": false,
        "root_state_unverified": false,
        "in_live_session": true,
        "saved_builds": many_saved_builds
    });
    let parsed_many = parse_list_json(many_json.to_string().as_bytes()).unwrap();
    assert_eq!(parsed_many.saved_builds.len(), 12);
    assert_eq!(
        parsed_many.saved_builds[0].first_ran_at,
        "2026-11-12T00:00:00Z"
    );

    let bad_version = json.to_string().replace("\"version\":1", "\"version\":2");
    assert_eq!(
        parse_list_json(bad_version.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    assert_eq!(parse_list_json(b"{not json"), Err(Failure::InvalidOutput));
    let duplicate_id = json.to_string().replace(&newer, &older);
    assert_eq!(
        parse_list_json(duplicate_id.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let blank_ts = json.to_string().replace("2026-11-28T10:00:00Z", "   ");
    assert_eq!(
        parse_list_json(blank_ts.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let huge_ts = "2".repeat(5000);
    let oversized = json.to_string().replace("2026-11-28T10:00:00Z", &huge_ts);
    assert_eq!(
        parse_list_json(oversized.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let ctrl_ts = json
        .to_string()
        .replace("2026-11-29T02:00:00Z", "2026-11-29\\n02:00:00Z");
    assert_eq!(
        parse_list_json(ctrl_ts.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let upper_id = json.to_string().replace(&newer, &"B".repeat(64));
    assert_eq!(
        parse_list_json(upper_id.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let bad_root = json.to_string().replace(&root_id, "not-a-root-id");
    assert_eq!(
        parse_list_json(bad_root.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let blank_build = json
        .to_string()
        .replace("0123456789abcdef0123456789abcdef01234567", "   ");
    assert_eq!(
        parse_list_json(blank_build.as_bytes()),
        Err(Failure::InvalidOutput)
    );
    let huge_build = json
        .to_string()
        .replace("0123456789abcdef0123456789abcdef01234567", &"f".repeat(200));
    assert_eq!(
        parse_list_json(huge_build.as_bytes()),
        Err(Failure::InvalidOutput)
    );
}

#[test]
fn badges_are_honest_active_hides_load_and_search_clears_confirmation() {
    let mut active = saved_build('1', "2026-11-29T05:00:00Z", "2026-11-29T05:10:00Z");
    active.is_active = true;
    active.is_pinned_loaded = true;
    active.acceptance = Acceptance::Gated;
    active.commit_subject = "feat: active pinned".into();

    let mut ungated = saved_build('2', "2026-11-28T12:00:00Z", "2026-11-28T13:00:00Z");
    ungated.acceptance = Acceptance::Ungated;
    ungated.requires_root_switch = true;
    ungated.build_id = "fedcba9876543210fedcba9876543210fedcba98".into();
    ungated.commit_subject = "wip: root changes".into();

    let mut dirty = saved_build('3', "2026-11-27T08:00:00Z", "2026-11-27T09:00:00Z");
    dirty.acceptance = Acceptance::Dirty;
    dirty.build_id = "1111222233334444555566667777888899990000-dirty".into();
    dirty.commit_subject = "local {subject} patch\x07\nsecond line".into();

    let mut unknown = saved_build('4', "2026-11-26T04:00:00Z", "2026-11-26T05:00:00Z");
    unknown.acceptance = Acceptance::Unknown;
    unknown.requires_root_switch = true;
    unknown.root_state_available = false;
    unknown.commit_subject = String::new();

    let snapshot = Snapshot {
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds: vec![
            active.clone(),
            ungated.clone(),
            dirty.clone(),
            unknown.clone(),
        ],
    };
    let (mut page, _loaded) = page_with(Ok(snapshot), Ok(StatusMessage::Prepared));
    settle(&mut page);

    let view = page.view();
    assert_eq!(
        form_helpers::require_row(&view, "saved_builds").kind,
        seeddesk_control_ui::RowKind::GroupHeading
    );
    assert_eq!(
        form_helpers::require_row(
            &view,
            &format!("saved_build:{}:heading", active.saved_build_id)
        )
        .kind,
        seeddesk_control_ui::RowKind::Heading
    );

    let active_heading = row_label(
        &page,
        &format!("saved_build:{}:heading", active.saved_build_id),
    );
    assert!(active_heading.contains("Active"), "{active_heading}");
    assert!(active_heading.contains("Loaded build"), "{active_heading}");
    assert!(active_heading.contains("Tested"), "{active_heading}");
    assert!(page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:pinned", active.saved_build_id)));
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:load", active.saved_build_id)));

    let ungated_heading = row_label(
        &page,
        &format!("saved_build:{}:heading", ungated.saved_build_id),
    );
    assert!(ungated_heading.contains("Untested"), "{ungated_heading}");
    assert!(!ungated_heading.contains("Tested"), "{ungated_heading}");
    assert!(
        ungated_heading.contains("System update requires password"),
        "{ungated_heading}"
    );
    assert_eq!(
        row_label(
            &page,
            &format!("saved_build:{}:load", ungated.saved_build_id)
        ),
        "Load fedcba987654"
    );

    // Dirty shows Local changes, preserves -dirty and literal {placeholder}, and strips control/extra lines.
    let dirty_heading = row_label(
        &page,
        &format!("saved_build:{}:heading", dirty.saved_build_id),
    );
    assert!(dirty_heading.contains("Local changes"), "{dirty_heading}");
    let dirty_details = row_label(
        &page,
        &format!("saved_build:{}:details", dirty.saved_build_id),
    );
    assert!(
        dirty_details.contains("111122223333-dirty"),
        "{dirty_details}"
    );
    assert!(
        dirty_details.contains("local {subject} patch"),
        "{dirty_details}"
    );
    assert!(!dirty_details.contains("second line"), "{dirty_details}");
    assert!(!dirty_details.contains('\x07'), "{dirty_details}");
    assert_eq!(
        row_label(&page, &format!("saved_build:{}:load", dirty.saved_build_id)),
        "Load 111122223333-dirty"
    );

    let unknown_heading = row_label(
        &page,
        &format!("saved_build:{}:heading", unknown.saved_build_id),
    );
    assert!(!unknown_heading.contains("Tested"), "{unknown_heading}");
    assert!(!unknown_heading.contains("Untested"), "{unknown_heading}");
    assert!(
        !unknown_heading.contains("Local changes"),
        "{unknown_heading}"
    );
    assert!(
        !unknown_heading.contains("System update requires password"),
        "{unknown_heading}"
    );
    assert!(
        unknown_heading.contains("System package archive unavailable"),
        "{unknown_heading}"
    );
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:load", unknown.saved_build_id)));

    let ask_ungated = action_of(
        &page,
        &format!("saved_build:{}:load", ungated.saved_build_id),
    );
    press(&mut page, &ask_ungated);
    assert!(page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:confirm:go", ungated.saved_build_id)));
    edit(&mut page, "search", "root changes");
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:confirm:go", ungated.saved_build_id)));

    for (query, expected_id) in [
        ("root changes", &ungated.saved_build_id),
        ("fedcba987654", &ungated.saved_build_id),
        ("2026-11-27", &dirty.saved_build_id),
        ("05:10:00Z", &active.saved_build_id),
    ] {
        edit(&mut page, "search", query);
        let headings: Vec<_> = page
            .view()
            .rows
            .into_iter()
            .filter(|row| row.id.ends_with(":heading"))
            .map(|row| row.id)
            .collect();
        assert_eq!(
            headings,
            vec![format!("saved_build:{expected_id}:heading")],
            "{query}"
        );
    }

    edit(&mut page, "search", "no-such-build-xyz");
    assert!(row_label(&page, "saved_builds:empty").contains("match your search"));
}

#[test]
fn inline_confirmation_covers_all_six_modes_stale_serial_and_snapshot_refresh() {
    let mut live_compat = saved_build('a', "2026-11-29T06:00:00Z", "2026-11-29T06:00:00Z");
    live_compat.in_live_session = true;
    live_compat.live_restart_supported = true;
    live_compat.requires_root_switch = false;

    let mut live_compat_pw = saved_build('b', "2026-11-29T05:00:00Z", "2026-11-29T05:00:00Z");
    live_compat_pw.in_live_session = true;
    live_compat_pw.live_restart_supported = true;
    live_compat_pw.requires_root_switch = true;

    let mut live_incompat = saved_build('c', "2026-11-29T04:00:00Z", "2026-11-29T04:00:00Z");
    live_incompat.in_live_session = true;
    live_incompat.live_restart_supported = false;
    live_incompat.requires_root_switch = false;

    let mut live_incompat_pw = saved_build('d', "2026-11-29T03:00:00Z", "2026-11-29T03:00:00Z");
    live_incompat_pw.in_live_session = true;
    live_incompat_pw.live_restart_supported = false;
    live_incompat_pw.requires_root_switch = true;

    let mut outside = saved_build('e', "2026-11-29T02:00:00Z", "2026-11-29T02:00:00Z");
    outside.in_live_session = false;
    outside.live_restart_supported = false;
    outside.requires_root_switch = false;

    let mut outside_pw = saved_build('f', "2026-11-29T01:00:00Z", "2026-11-29T01:00:00Z");
    outside_pw.in_live_session = false;
    outside_pw.live_restart_supported = false;
    outside_pw.requires_root_switch = true;

    let first_snapshot = Snapshot {
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds: vec![
            live_compat.clone(),
            live_compat_pw.clone(),
            live_incompat.clone(),
            live_incompat_pw.clone(),
            outside.clone(),
            outside_pw.clone(),
        ],
    };
    let mut updated_snapshot = first_snapshot.clone();
    updated_snapshot.saved_builds[0].commit_subject = "updated subject after refresh".into();

    let (mut page, loaded) = page_with_sequence(
        vec![Ok(first_snapshot.clone()), Ok(updated_snapshot.clone())],
        Ok(updated_snapshot),
        Ok(StatusMessage::HelperOutput(
            "Prepared for next login.".into(),
        )),
    );
    settle(&mut page);

    // Saved builds sharing a short build ID get distinct command-palette button labels.
    assert_eq!(
        row_label(
            &page,
            &format!("saved_build:{}:load", live_compat.saved_build_id)
        ),
        "Load 0123456789ab (aaaaaaaa)"
    );
    assert_eq!(
        row_label(
            &page,
            &format!("saved_build:{}:load", live_compat_pw.saved_build_id)
        ),
        "Load 0123456789ab (bbbbbbbb)"
    );

    // Confirming with the current serial WITHOUT a prior ask must be ignored.
    let current_serial = action_of(
        &page,
        &format!("saved_build:{}:load", live_compat.saved_build_id),
    )
    .rsplit(':')
    .next()
    .unwrap()
    .to_owned();
    press(
        &mut page,
        &format!("confirm:{}:{current_serial}", live_compat.saved_build_id),
    );
    assert!(loaded.lock().unwrap().is_empty());

    for (entry, expected_substr) in [
        (&live_compat, "close all open applications"),
        (&live_compat_pw, "administrator password"),
        (&live_incompat, "without closing open applications"),
        (&live_incompat_pw, "host system package updates immediately"),
        (&outside, "prepared for your next SeedDesk login"),
        (&outside_pw, "Administrator password authentication"),
    ] {
        let ask = action_of(&page, &format!("saved_build:{}:load", entry.saved_build_id));
        press(&mut page, &ask);
        let note = row_label(
            &page,
            &format!("saved_build:{}:confirm:note", entry.saved_build_id),
        );
        assert!(note.contains(expected_substr), "{note}");
        assert!(loaded.lock().unwrap().is_empty(), "ask never loads yet");
    }

    // Stale serial on confirm must be ignored without closing current confirmation.
    press(
        &mut page,
        &format!("confirm:{}:999", outside_pw.saved_build_id),
    );
    assert!(loaded.lock().unwrap().is_empty());

    let stale_confirm = action_of(
        &page,
        &format!("saved_build:{}:confirm:go", outside_pw.saved_build_id),
    );
    press(&mut page, "refresh");
    settle(&mut page);
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:confirm:go", outside_pw.saved_build_id)));
    press(&mut page, &stale_confirm);
    assert!(loaded.lock().unwrap().is_empty());

    let ask_again = action_of(
        &page,
        &format!("saved_build:{}:load", outside_pw.saved_build_id),
    );
    press(&mut page, &ask_again);
    press(&mut page, "cancel");
    assert!(page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:load", outside_pw.saved_build_id)));

    let ask_final = action_of(
        &page,
        &format!("saved_build:{}:load", outside_pw.saved_build_id),
    );
    press(&mut page, &ask_final);
    let confirm_final = action_of(
        &page,
        &format!("saved_build:{}:confirm:go", outside_pw.saved_build_id),
    );
    press(&mut page, &confirm_final);
    settle(&mut page);
    assert_eq!(
        *loaded.lock().unwrap(),
        vec![(outside_pw.saved_build_id.clone(), true)]
    );
    assert_eq!(row_label(&page, "status:last"), "Prepared for next login.");
}

#[test]
fn error_pending_unverified_and_failed_load_refresh_snapshot_and_say_the_detail_once() {
    let (mut missing, _) = page_with(Err(Failure::HelperMissing), Ok(StatusMessage::Prepared));
    settle(&mut missing);
    let notice = missing.view().notice.expect("helper missing notice");
    assert!(notice.contains("sudo make run-fast"), "{notice}");

    let (mut timed_out, _) = page_with(Err(Failure::TimedOut), Ok(StatusMessage::Prepared));
    settle(&mut timed_out);
    let notice = timed_out.view().notice.expect("timeout notice");
    assert!(notice.contains("timed out"), "{notice}");

    // Failed Load refreshes the snapshot immediately so a transition into
    // root_state_unverified hides Load buttons and suppresses redundant badges,
    // while the notice keeps the recovery commands in view, once, however long the list.
    let mut target = saved_build('e', "2026-11-29T00:00:00Z", "2026-11-29T00:00:00Z");
    target.requires_root_switch = true;
    let initial = Snapshot {
        root_state_pending: true,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds: vec![target.clone()],
    };
    let mut damaged_saved_build = target.clone();
    damaged_saved_build.root_state_available = false;
    damaged_saved_build.root_state_unverified = true;
    let after_failure = Snapshot {
        root_state_pending: true,
        root_state_unverified: true,
        in_live_session: true,
        saved_builds: vec![damaged_saved_build],
    };

    let (mut page, _) = page_with_sequence(
        vec![Ok(initial), Ok(after_failure.clone())],
        Ok(after_failure),
        Err(Failure::AuthorizationCancelled(Some(
            "From a terminal or TTY, run:\n  sudo /usr/lib/seeddesk/root-state-activate v1 aaa"
                .into(),
        ))),
    );
    settle(&mut page);
    assert!(row_label(&page, "root:state").contains("sudo make run-fast"));
    let ask = action_of(
        &page,
        &format!("saved_build:{}:load", target.saved_build_id),
    );
    press(&mut page, &ask);
    let go = action_of(
        &page,
        &format!("saved_build:{}:confirm:go", target.saved_build_id),
    );
    press(&mut page, &go);
    settle(&mut page);

    let notice = page
        .view()
        .notice
        .expect("auth cancelled with tty fallback");
    assert!(
        notice.contains("Nothing was changed")
            && notice.contains("sudo /usr/lib/seeddesk/root-state-activate v1 aaa"),
        "{notice}"
    );
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|row| row.label.contains("root-state-activate")));
    assert!(row_label(&page, "root:state").contains("damaged or unverified"));
    assert!(!page.view().rows.iter().any(|r| r.id.ends_with(":load")));
    let heading = row_label(
        &page,
        &format!("saved_build:{}:heading", target.saved_build_id),
    );
    assert!(
        !heading.contains("System update requires password"),
        "{heading}"
    );
    assert!(
        !heading.contains("System package archive unavailable"),
        "{heading}"
    );
}

#[test]
fn every_saved_build_is_listed_however_many_there_are() {
    let saved_builds: Vec<_> = (0..200)
        .map(|index| {
            let mut item = saved_build('a', "2026-11-29T04:00:00Z", "2026-11-29T04:30:00Z");
            item.saved_build_id = format!("{index:064x}");
            item
        })
        .collect();
    let snapshot = Snapshot {
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds,
    };
    let (mut page, _) = page_with(Ok(snapshot), Ok(StatusMessage::Prepared));
    settle(&mut page);
    let headings = page
        .view()
        .rows
        .iter()
        .filter(|row| row.id.starts_with("saved_build:") && row.id.ends_with(":heading"))
        .count();
    assert_eq!(headings, 200);
}

#[test]
fn installations_section_opens_in_real_settings_window_and_switches_language_live() {
    let mut item = saved_build('f', "2026-11-29T04:00:00Z", "2026-11-29T04:30:00Z");
    item.acceptance = Acceptance::Gated;
    item.requires_root_switch = true;
    let snapshot = Snapshot {
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds: vec![item.clone()],
    };

    with_language(Language::German, || {
        let (mut model, _) = page_with(Ok(snapshot.clone()), Ok(StatusMessage::SwitchCompleted));
        settle(&mut model);
        assert_eq!(model.view().title, "Installationen");
        let heading = row_label(
            &model,
            &format!("saved_build:{}:heading", item.saved_build_id),
        );
        assert!(heading.contains("Getestet"), "{heading}");
        assert!(
            heading.contains("Systemaktualisierung erfordert Passwort"),
            "{heading}"
        );
        assert_eq!(
            row_label(&model, &format!("saved_build:{}:load", item.saved_build_id)),
            "Stand 0123456789ab laden"
        );
        let ask = action_of(&model, &format!("saved_build:{}:load", item.saved_build_id));
        press(&mut model, &ask);
        let go = action_of(
            &model,
            &format!("saved_build:{}:confirm:go", item.saved_build_id),
        );
        press(&mut model, &go);
        settle(&mut model);
        assert_eq!(
            row_label(&model, "status:last"),
            "SeedDesk hat den Wechsel zum ausgewählten Stand abgeschlossen."
        );
    });

    let woke = Arc::new(Shared::new(0usize));
    let woke_clone = Arc::clone(&woke);
    let (fixture_model, _) = page_with(Ok(snapshot), Ok(StatusMessage::Prepared));
    let mut window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        window_shell::Window::new("Settings", 960, 720),
        move |desk, first| {
            let wake_signal = Arc::clone(&woke_clone);
            crate::Settings::for_test_page(
                desk,
                first,
                crate::page::PageId::Installations,
                Box::new(crate::form::FormPage::new(
                    Text::new().unwrap(),
                    crate::page::entry(crate::page::PageId::Installations).title,
                    Box::new(fixture_model),
                    Box::new(move || {
                        wake_signal.update(|count| *count += 1);
                    }),
                )),
            )
        },
    );
    window.with(|app, desk| app.show_section(desk, "installations"));
    assert_eq!(
        window.app().selected_page(),
        crate::page::PageId::Installations
    );
    assert_eq!(
        crate::activation::page_of("installations"),
        Some(crate::page::PageId::Installations)
    );

    let wait_for_wake = |after: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let bound = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
        };
        assert!(
            woke.wait_until(&bound, |count| *count > after).is_some(),
            "FormPage actor did not publish updated view"
        );
    };
    wait_for_wake(0);
    let _english_frame = window.frame();
    window.with(|app, desk| {
        let _ = app.shell.poll(desk.fields(), Instant::now());
    });
    let _english_frame = window.frame();
    let english_inv = crate::shell::inspect::inventory(&mut window.app_mut().shell, 2048).unwrap();
    let english_nodes = english_inv["nodes"].as_array().unwrap();
    assert!(
        english_nodes
            .iter()
            .any(|node| node["label"] == "Load 0123456789ab"),
        "expected English saved build button in inventory: {english_inv}"
    );

    let before_german = *woke.lock();
    with_language(Language::German, || {
        window.regional_changed(true);
        assert_eq!(window.title(), "Einstellungen");
        wait_for_wake(before_german);
        window.with(|app, desk| {
            let _ = app.shell.poll(desk.fields(), Instant::now());
        });
        let _german_frame = window.frame();
        let german_inv =
            crate::shell::inspect::inventory(&mut window.app_mut().shell, 2048).unwrap();
        let german_nodes = german_inv["nodes"].as_array().unwrap();
        assert!(
            german_nodes
                .iter()
                .any(|node| node["label"] == "Stand 0123456789ab laden"),
            "expected German saved build button after live switch: {german_inv}"
        );
        assert!(
            german_nodes
                .iter()
                .any(|node| node["label"] == "Aktualisieren"),
            "expected German Refresh button after live switch: {german_inv}"
        );
    });
    window.ask_to_close();
    assert!(!window.is_open(window.window()));
}

#[test]
fn host_service_subprocess_list_stderr_timeout_unlinked_stdio_and_error_classification() {
    let mut missing = HostService::with_helper("/nonexistent/seeddesk-saved-build-test-helper");
    assert_eq!(missing.list(), Err(Failure::HelperMissing));
    assert_eq!(
        missing.load(&"a".repeat(64), false),
        Err(Failure::HelperMissing)
    );
    assert_eq!(missing.load("not-hex", false), Err(Failure::InvalidOutput));

    let temp = Directory::new("settings-installations-backend");
    let saved_build_id = "1".repeat(64);

    let list_ok = write_script(
        &temp,
        "list-ok.sh",
        &format!(
            "#!/bin/sh\n\
             printf '%s' '{{\"version\":1,\"root_state_pending\":false,\"root_state_unverified\":false,\
             \"in_live_session\":true,\"extra\":1,\"saved_builds\":[{{\"saved_build_id\":\"{saved_build_id}\",\
             \"root_state_id\":\"\",\"first_ran_at\":\"2026-11-29T01:00:00Z\",\
             \"last_ran_at\":\"2026-11-29T01:00:00Z\",\
             \"build_id\":\"0123456789abcdef0123456789abcdef01234567\",\
             \"commit_subject\":\"hello\",\"acceptance\":\"gated\",\"is_active\":true,\
             \"is_pinned_loaded\":false,\"requires_root_switch\":false,\
             \"root_state_available\":true,\"root_state_pending\":false,\
             \"root_state_unverified\":false,\"in_live_session\":true,\
             \"live_restart_supported\":true,\"spoken_login_contracts\":[1]}}]}}'\n"
        ),
    );
    let mut svc = HostService::with_helper(list_ok.to_str().unwrap());
    let snap = svc.list().expect("valid helper list");
    assert_eq!(snap.saved_builds.len(), 1);
    assert_eq!(snap.saved_builds[0].saved_build_id, saved_build_id);

    let list_stderr_fail = write_script(
        &temp,
        "list-stderr-fail.sh",
        "#!/bin/sh\nprintf 'seeddesk-saved-build: unsafe permissions on runtime directory\\n' >&2\nexit 1\n",
    );
    let mut svc = HostService::with_helper(list_stderr_fail.to_str().unwrap());
    match svc.list() {
        Err(Failure::CommandFailed(detail)) => {
            assert!(
                detail.contains("unsafe permissions on runtime directory"),
                "{detail}"
            );
        }
        other => panic!("expected CommandFailed with stderr detail, got {other:?}"),
    }

    let list_hang = write_script(
        &temp,
        "list-hang.sh",
        "#!/bin/sh\nexec /usr/bin/python3 -c 'import signal; signal.pause()'\n",
    );
    let mut hang_svc = HostService::with_helper_and_list_timeout(
        list_hang.to_str().unwrap(),
        Duration::from_millis(200),
    );
    assert_eq!(hang_svc.list(), Err(Failure::TimedOut));

    // 4. `load` with > 80 KiB apt preamble uses unlinked regular files (never
    // SIGPIPE) and extracts ONLY seeddeskctl's summary line (no apt lines).
    let load_verbose_ok = write_script(
        &temp,
        "load-verbose-ok.sh",
        &format!(
            "#!/bin/sh\n\
             /usr/bin/python3 -c 'import sys; \
             sys.stdout.write(\"Unpacking seeddesk-root ...\\n\" * 3500); \
             sys.stdout.write(\"Saved build {saved_build_id} (build 0123456789ab) is ready and will start on the next SeedDesk login.\\n\"); \
             sys.stderr.write(\"dpkg: notice\\n\" * 7000)'\n"
        ),
    );
    let mut svc = HostService::with_helper(load_verbose_ok.to_str().unwrap());
    let summary = match svc.load(&saved_build_id, true) {
        Ok(StatusMessage::HelperOutput(text)) => text,
        other => panic!("expected HelperOutput, got {other:?}"),
    };
    assert!(
        summary.starts_with(&format!("Saved build {saved_build_id} ")),
        "{summary}"
    );
    assert!(
        !summary.contains("Unpacking seeddesk-root"),
        "raw package-manager output must never leak into summary: {summary}"
    );

    // 4b. Fallback completion banner on stderr takes precedence over package-manager stdout.
    let load_fallback_stderr = write_script(
        &temp,
        "load-fallback-stderr.sh",
        "#!/bin/sh\n\
         printf 'Unpacking seeddesk-host-install ...\\nSetting up seeddesk-host-install ...\\n'\n\
         printf 'SeedDesk completed switching to the selected saved build.\\n' >&2\n\
         exit 0\n",
    );
    let mut svc = HostService::with_helper(load_fallback_stderr.to_str().unwrap());
    assert_eq!(
        svc.load(&saved_build_id, true),
        Ok(StatusMessage::SwitchCompleted)
    );

    // 4c. Exit 0 with only package-manager stdout (e.g. live restart) returns Prepared,
    // never leaking raw package-manager output into status:last.
    let load_apt_only_ok = write_script(
        &temp,
        "load-apt-only-ok.sh",
        "#!/bin/sh\nprintf 'Unpacking seeddesk-host-install ...\\nProcessing triggers ...\\n'\nexit 0\n",
    );
    let mut svc = HostService::with_helper(load_apt_only_ok.to_str().unwrap());
    assert_eq!(svc.load(&saved_build_id, true), Ok(StatusMessage::Prepared));

    // 5. Exit 126 with clean cancel banner classifies as AuthorizationCancelled(None)
    // even if cached requires_root_switch was false (TOCTOU resilience).
    let load_cancel_126 = write_script(
        &temp,
        "load-cancel-126.sh",
        "#!/bin/sh\n\
         printf 'Root-state authorization did not complete; user-space installation was not modified.\\n\
         From a terminal or TTY, run:\\n\
           sudo /usr/lib/seeddesk/root-state-activate v1 aaaa\\n' >&2\n\
         exit 126\n",
    );
    let mut svc = HostService::with_helper(load_cancel_126.to_str().unwrap());
    assert_eq!(
        svc.load(&saved_build_id, false),
        Err(Failure::AuthorizationCancelled(None))
    );

    let load_cancel_127 = write_script(
        &temp,
        "load-cancel-127.sh",
        "#!/bin/sh\n\
         printf 'Root-state authorization did not complete; user-space installation was not modified.\\n\
         From a terminal or TTY, run:\\n\
           sudo /usr/lib/seeddesk/root-state-activate v1 bbbb\\n\
           /usr/lib/seeddesk/seeddesk-saved-build load 1111\\n' >&2\n\
         exit 127\n",
    );
    let mut svc = HostService::with_helper(load_cancel_127.to_str().unwrap());
    match svc.load(&saved_build_id, true) {
        Err(Failure::AuthorizationCancelled(Some(fallback))) => {
            assert!(
                fallback.contains("sudo /usr/lib/seeddesk/root-state-activate v1 bbbb"),
                "{fallback}"
            );
            assert!(
                !fallback.contains("Root-state authorization did not complete"),
                "{fallback}"
            );
            assert!(fallback.lines().count() <= MAX_DETAIL_LINES, "{fallback}");
        }
        other => panic!("expected AuthorizationCancelled(Some(_)), got {other:?}"),
    }

    // 7. Exit 127 with > 80 KiB short apt warnings + unverified recovery lines
    // must NEVER be misclassified as AuthorizationCancelled and must cap line
    // count so View.notice never clips the trailing recovery commands.
    let load_unverified_127 = write_script(
        &temp,
        "load-unverified-127.sh",
        "#!/bin/sh\n\
         /usr/bin/python3 -c 'import sys; \
         sys.stderr.write(\"apt warning line\\n\" * 5000); \
         sys.stderr.write(\"SeedDesk\\x27s /var/lib/seeddesk/current-root-state-id is damaged or untrusted; user-space installation was not modified.\\nInspect it or repair the host root state with:\\n  sudo make run-fast\\n\")'\n\
         exit 127\n",
    );
    let mut svc = HostService::with_helper(load_unverified_127.to_str().unwrap());
    match svc.load(&saved_build_id, true) {
        Err(Failure::CommandFailed(detail)) => {
            assert!(detail.contains("damaged or untrusted"), "{detail}");
            assert!(detail.contains("sudo make run-fast"), "{detail}");
            assert!(
                detail.lines().count() <= MAX_DETAIL_LINES,
                "too many lines would clip in View.notice: {detail}"
            );
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }

    let cr_progress =
        "Downloading 10%\rDownloading 50%\rDownloading 100%\rFinal recovery:\n  sudo fix";
    let tail = sanitize_multiline_tail(cr_progress, MAX_DETAIL_BYTES, 2);
    assert_eq!(tail, "Final recovery:\n  sudo fix");
    assert_eq!(
        decode_tail_utf8(&[0x9F, 0x98, 0x80, b'o', b'k'], true),
        "ok"
    );
}

#[test]
fn actions_are_ignored_while_operation_is_running() {
    struct PendingJob;
    impl Job for PendingJob {
        fn is_finished(&self) -> bool {
            false
        }
        fn join(self: Box<Self>) -> Outcome {
            Outcome::default()
        }
    }

    let item = saved_build('9', "2026-11-29T01:00:00Z", "2026-11-29T01:00:00Z");
    let snap = Snapshot {
        root_state_pending: false,
        root_state_unverified: false,
        in_live_session: true,
        saved_builds: vec![item.clone()],
    };
    let calls = Arc::new(AtomicU64::new(0));
    let calls_ref = Arc::clone(&calls);
    let controller = Controller::with_start(Box::new(move |_| {
        let n = calls_ref.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            Ok(Box::new(Done(Outcome {
                snapshot: Some(snap.clone()),
                status: None,
                failure: None,
            })) as Box<dyn Job>)
        } else {
            Ok(Box::new(PendingJob) as Box<dyn Job>)
        }
    }));
    let mut page = Installations::with_controller(controller);
    settle(&mut page);

    let ask = action_of(&page, &format!("saved_build:{}:load", item.saved_build_id));
    let serial = ask.rsplit(':').next().unwrap().to_owned();
    press(&mut page, "refresh");
    assert!(page.refresh_within().is_some());
    assert_eq!(
        row_label(&page, "progress:what"),
        "Reading saved installations…"
    );

    // While running, ask and confirm must both be ignored.
    press(&mut page, &ask);
    assert!(!page
        .view()
        .rows
        .iter()
        .any(|r| r.id == format!("saved_build:{}:confirm:go", item.saved_build_id)));
    press(
        &mut page,
        &format!("confirm:{}:{serial}", item.saved_build_id),
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
