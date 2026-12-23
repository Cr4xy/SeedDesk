use super::*;
use crate::tests_prelude::*;
use crate::DEFAULT_SIDEBAR_WIDTH;

#[test]
fn narrow_headers_reserve_the_worktree_information_below_every_action() {
    let previous = seeddesk_ui::appearance::current();
    for size in [
        seeddesk_ui::appearance::TextSize::default(),
        seeddesk_ui::appearance::TextSize::LARGEST,
    ] {
        let mut appearance = previous.clone();
        appearance.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(appearance);
        let layout = HeaderLayout::new(230, 1280);
        assert!(layout.information_top.is_some());
        let path = header_worktree_path_area(230, 1280, layout.controls_space);
        assert!(path.width >= seeddesk_ui::appearance::metric(240));
        assert!(path.y + path.height <= layout.bottom);
        for control in layout.controls {
            assert!(
                control.y + control.height < path.y,
                "{control:?} overlaps {path:?}"
            );
        }
        let font = test_font();
        for text in ["/short", "/a/long/worktree/path/".repeat(30).as_str()] {
            let fitted = header_worktree_path_line(&font, text, 230, 1280, path.width);
            assert_eq!(fitted.byte_at(&font, text, 100_000.0), text.len());
            assert_eq!(
                HeaderLayout::new(230, 1280),
                layout,
                "content never changes the reserved band"
            );
        }
    }
    seeddesk_ui::appearance::adopt(previous);
    let layout = HeaderLayout::new(230, 1800);
    assert!(layout.information_top.is_none());
    assert_eq!(layout.bottom, seeddesk_ui::appearance::metric(126));
    let path = header_worktree_path_area(230, 1800, layout.controls_space);
    assert_eq!(path.y, header_worktree_path_hit_top());
    assert_eq!(path.height, header_worktree_path_hit_height());
}

#[test]
fn the_header_controls_pack_against_the_right_edge_without_overlapping() {
    let previous = seeddesk_ui::appearance::current();
    seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
    for stop in [false, true] {
        let point = header_point_area(DEFAULT_SIDEBAR_WIDTH, 1000, false, stop);
        let takeover = header_takeover_area(DEFAULT_SIDEBAR_WIDTH, 1000, false, stop);
        assert_eq!(
            1000 - (point.x + point.width / 2),
            71,
            "visual_constants.py MUTATOR_POINT_CENTER_FROM_RIGHT"
        );
        assert_eq!(
            1000 - (takeover.x + takeover.width / 2),
            290,
            "visual_constants.py MUTATOR_TAKEOVER_CENTER_FROM_RIGHT and _BESIDE_STOP"
        );
        assert_eq!(
            point.y + 23 - 6,
            95,
            "visual_constants.py MUTATOR_POINT_CENTER_Y"
        );
        assert!(takeover.x + takeover.width <= point.x);
        assert_eq!(point.x + point.width, 1000 - HEADER_ACTION_RIGHT);
    }
    seeddesk_ui::appearance::adopt(previous);
}

#[test]
fn only_a_header_needing_three_rows_of_controls_folds_them() {
    use seeddesk_ui::appearance::{self, Snapshot};
    let previous = appearance::current();
    appearance::adopt(Snapshot::default());
    let sizes = HeaderSizes::read();
    let left = DEFAULT_SIDEBAR_WIDTH + appearance::metric(8);
    let rows = |width: u32| {
        let right = i32::try_from(width).unwrap() - HEADER_ACTION_RIGHT;
        HeaderLayout::flow(&sizes, left, right, sizes.action_top).rows
    };
    for width in [crate::INITIAL_WIDTH, 1000, 1280, 1800] {
        let layout = HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, width);
        assert!(layout.collapsed.is_none(), "{width} folded its controls");
        assert!(rows(width) <= HEADER_MOST_CONTROL_ROWS);
    }
    let threshold = (300..crate::INITIAL_WIDTH)
        .rev()
        .find(|width| {
            HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, *width)
                .collapsed
                .is_some()
        })
        .expect("some narrow width folds the controls");
    assert!(HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, threshold + 1)
        .collapsed
        .is_none());
    assert_eq!(rows(threshold + 1), HEADER_MOST_CONTROL_ROWS);
    assert!(rows(threshold) > HEADER_MOST_CONTROL_ROWS);
    // The phone-shaped window of a 1080-pixel-wide display at 200 %
    // folds them, and its header is no taller than a wide window's.
    let phone = HeaderLayout::new(180, 540);
    assert!(phone.collapsed.is_some());
    assert_eq!(phone.bottom, HeaderLayout::new(180, 1800).bottom);
    assert!(phone.information_top.is_none());
    appearance::adopt(previous);
}

#[test]
fn reserved_slots_never_intersect_the_path_advisory_or_title() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let previous = appearance::current();
    let font = test_font();
    let intersects = |a: Area, b: Area| {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    };
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        for (sidebar, width) in [(280, 640), (230, 980), (230, 1280), (230, 1800)] {
            let layout = HeaderLayout::new(sidebar, width);
            let path = header_worktree_path_area(sidebar, width, layout.controls_space);
            let advisory = header_candidate_advisory_area(sidebar, width);
            let title = Area {
                x: sidebar + 28,
                y: header_title_baseline() - appearance::metric(30),
                width: text_width(&font, "Mutator", appearance::text_pixels(25.0)).ceil() as i32,
                height: appearance::metric(36),
            };
            // A narrow header's open panel stands over the path and the
            // conversation alike, and answers presses before both; what
            // stands in the header itself is its compact control.
            if let Some(collapsed) = layout.collapsed {
                assert!(
                    !intersects(collapsed.toggle, path),
                    "{size:?} {width}: the compact control overlaps path"
                );
                assert!(
                    !intersects(collapsed.toggle, title),
                    "{size:?} {width}: the compact control overlaps title"
                );
                assert!(collapsed.toggle.y + collapsed.toggle.height <= layout.bottom);
            }
            for (index, slot) in layout.controls.iter().enumerate() {
                if let Some(collapsed) = layout.collapsed {
                    let panel = collapsed.panel;
                    assert!(
                        slot.x >= panel.x
                            && slot.y >= panel.y
                            && slot.x + slot.width <= panel.x + panel.width
                            && slot.y + slot.height <= panel.y + panel.height,
                        "{size:?} {width}: slot {index} stands outside the panel"
                    );
                } else {
                    assert!(
                        !intersects(*slot, path),
                        "{size:?} {width}: slot {index} overlaps path"
                    );
                }
                assert!(
                    !intersects(*slot, advisory),
                    "{size:?} {width}: slot {index} overlaps advisory"
                );
                assert!(
                    !intersects(*slot, title),
                    "{size:?} {width}: slot {index} overlaps title"
                );
                for other in &layout.controls[index + 1..] {
                    assert!(!intersects(*slot, *other), "{slot:?} overlaps {other:?}");
                }
            }
        }
    }
    appearance::adopt(previous);
}

#[test]
fn candidate_hover_cards_follow_projected_upper_panel_anchors() {
    let font = test_font();
    let anchor = header_action_area(280, 640);
    let viewport = Area {
        x: 280,
        y: 40,
        width: 340,
        height: 320,
    };
    let bar = Scrollbar {
        x: 622,
        track_top: 40,
        track_height: 320,
        total: 600,
        visible: 320,
        offset: 0,
    };
    let content = ContentViewport {
        viewport,
        origin: 40,
        page_height: 720,
        scrollbar: bar,
    };
    for plain in [false, true] {
        let question = crate::QuestionViewport {
            plain,
            field_limit: 1,
            extra: 280,
            origin: 40,
            viewport,
            scrollbar: bar,
        };
        for projected in [
            upper_screen_area(anchor, Some(content), None),
            upper_screen_area(anchor, None, Some(question)),
        ] {
            for (card, lines) in [
                blocked_try_tooltip_layout(projected, &font, 640, 480, "Unavailable here"),
                candidate_detail_card_layout(projected, &font, 640, 480, BUILD_PREVIEW_DETAIL),
                candidate_advisory_card_layout(projected, &font, 640, 480, "Large payload"),
            ] {
                assert!(!lines.is_empty());
                assert!(card.y >= projected.y + projected.height);
                assert!(card.x >= 0 && card.x + card.width <= 640);
                assert!(card.y + card.height <= 480);
            }
        }
    }
}

#[test]
fn restart_warning_is_an_explicit_fixed_button() {
    let area = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let center = (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
    assert_eq!(
        restart_control_target(
            center,
            DEFAULT_SIDEBAR_WIDTH,
            INITIAL_WIDTH,
            Some(RestartControlState::Ready)
        ),
        Some(ClickTarget::RestartSeedDesk)
    );
    assert_eq!(
        restart_control_target(center, DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, None),
        None
    );
    // A control that cannot act still owns its box, so a press on it does
    // nothing rather than reaching the title bar behind it.
    assert_eq!(
        restart_control_target(
            center,
            DEFAULT_SIDEBAR_WIDTH,
            INITIAL_WIDTH,
            Some(RestartControlState::Blocked)
        ),
        Some(ClickTarget::BlockedRestart)
    );
    assert!(ClickTarget::RestartSeedDesk.is_button());
    assert!(!ClickTarget::BlockedRestart.is_button());
    assert!(area.y + area.height < header_action_top());
    assert_eq!(RestartControlState::Ready.label(), "Restart SeedDesk");
    assert_eq!(
        RestartControlState::ReadyAfterBuild.label(),
        "Build and restart"
    );
    assert_eq!(RestartControlState::Blocked.label(), "Restart SeedDesk");
    assert_eq!(RestartControlState::Confirming.label(), "Confirm restart");
    assert_eq!(
        RestartControlState::ConfirmingWithBuild.label(),
        "Confirm build and restart"
    );
    assert_eq!(RestartControlState::Building.label(), "Building…");
    assert_eq!(RestartControlState::Restarting.label(), "Restarting…");
    let offered = [
        RestartControlState::Ready,
        RestartControlState::ReadyAfterBuild,
        RestartControlState::Blocked,
    ];
    for state in offered {
        let tooltip = state.tooltip();
        assert!(!tooltip.is_empty());
        assert!(!tooltip.contains("GateScope"), "{tooltip}");
    }
    assert_ne!(offered[0].tooltip(), offered[1].tooltip());
    assert_ne!(offered[1].tooltip(), offered[2].tooltip());
    assert!(RestartControlState::Blocked
        .tooltip()
        .contains("Commit or discard"));
}

/// A press aimed at close, maximize, minimize, the sound control, or the
/// attention sign must never land on the whole-session restart: the
/// control stands below that row and, with room, wholly to its left.
#[test]
fn restart_control_stands_clear_of_the_title_bar_control_row() {
    let row_bottom = WINDOW_CONTROL_TOP + WINDOW_CONTROL_SIZE;
    for (sidebar, width) in [
        (DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
        (DEFAULT_SIDEBAR_WIDTH, 2560),
        (DEFAULT_SIDEBAR_WIDTH, 640),
        (MIN_SIDEBAR_WIDTH, 640),
        (MAX_SIDEBAR_WIDTH, INITIAL_WIDTH),
        (MAX_SIDEBAR_WIDTH, 920),
    ] {
        let area = header_restart_area(sidebar, width);
        assert!(
            area.y > row_bottom,
            "{sidebar}/{width}: the control sits below the title-bar controls"
        );
        assert!(area.y + area.height < header_action_top());
        let row: Vec<Area> = WindowControl::ALL
            .iter()
            .map(|control| window_control_area(width, *control))
            .chain([attention_badge_area(width)])
            .collect();
        for control in &row {
            let apart = area.x + area.width <= control.x
                || control.x + control.width <= area.x
                || area.y + area.height <= control.y
                || control.y + control.height <= area.y;
            assert!(
                apart,
                "{sidebar}/{width}: the restart control overlaps a control at {control:?}"
            );
        }
        assert!(
            area.x + area.width + WINDOW_CONTROL_GAP
                <= window_control_area(width, WindowControl::Minimize).x,
            "{sidebar}/{width}: never under minimize, maximize, or close"
        );
        let status_left = themed_metric(|s| s.header.status_left);
        let minimize = window_control_area(width, WindowControl::Minimize);
        assert!(
            area.x >= sidebar + status_left
                || area.x + area.width + WINDOW_CONTROL_GAP == minimize.x,
            "{sidebar}/{width}: the window's name yields only to keep clear of minimize"
        );
        let room = header_status_room(sidebar, width, true);
        assert!(
            room == 0 || sidebar + status_left + room + HEADER_CONTROL_GAP <= area.x,
            "{sidebar}/{width}: the status stops short of the control"
        );
    }
    let roomy = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    assert_eq!(
        roomy.x + roomy.width + HEADER_CONTROL_GAP,
        attention_badge_area(INITIAL_WIDTH).x,
        "with room, the whole control row stands to its right"
    );
    assert_eq!(
        header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, false),
        i32::try_from(INITIAL_WIDTH).unwrap()
            - HEADER_ACTION_RIGHT
            - DEFAULT_SIDEBAR_WIDTH
            - themed_metric(|s| s.header.status_left),
        "without the control the status may run to the header's margin"
    );
    assert!(
        header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, true)
            < header_status_room(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, false)
    );
    assert_eq!(
        header_status_room(MAX_SIDEBAR_WIDTH, 920, true),
        0,
        "a squeezed status gives up entirely rather than running under the control"
    );
}
#[test]
fn a_brand_new_chat_never_claims_to_have_a_recorded_conversation() {
    let dormant = SharedLiveness::Dormant;

    assert_eq!(
        header_workspace_state(None, &dormant, true, false, false),
        "new chat; write its first message to start it"
    );
    assert_eq!(
        header_workspace_state(None, &dormant, true, false, true),
        "new chat; its first message is starting it",
        "the interval while the first message prepares the worktree is still a new chat"
    );
    assert_eq!(
        header_workspace_state(None, &dormant, true, true, false),
        "recorded conversation; write to continue it",
        "a genuinely started dormant conversation keeps its resume instruction"
    );
}

#[test]
fn a_new_chat_being_saved_reads_as_the_saved_chat_will() {
    assert_eq!(
        header_workspace_state(None, &SharedLiveness::NewChatPending, false, false, false),
        header_workspace_state(None, &SharedLiveness::Dormant, false, false, false),
        "the header must not change when the saved row replaces the placeholder"
    );
}

#[test]
fn dormant_chat_offers_its_restored_build_without_starting_an_agent() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 73).unwrap();
    seeddesk_atomic_file::write(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { println!(\"durable preview\"); }\n",
    )
    .unwrap();
    run_git(
        &workspace.path,
        &["add", "crates/seeddesk-desktop/src/main.rs"],
    );
    run_git(&workspace.path, &["commit", "-q", "-m", "durable preview"]);
    let head_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"]).unwrap();
    write_test_protected_build(&workspace, head_oid.trim());

    let store = ChatStore::open(&repository).unwrap();
    let claim = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .expect("claim dormant test chat");
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let mut session = ChatSession::open(
        73,
        agent,
        workspace,
        ChatOwnership {
            store,
            _claim: claim,
        },
    )
    .unwrap();
    session.retains_dormant_build = true;
    let mut chat = Chat::new(agent);
    chat.status = ChatStatus::Ready;

    assert!(
        session.runner.is_none(),
        "restoring Try must start no agent"
    );
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::Ordinary),
        Some(CandidateAction::Try)
    );
    chat.live_subordinate_agents = 1;
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::Ordinary),
        None,
        "a retained candidate cannot be offered while a collaboration agent can still edit it"
    );
    chat.live_subordinate_agents = 0;
    assert_eq!(
        session.candidate_action(&chat, None, CandidateRequest::Ordinary),
        Some(CandidateAction::Try)
    );
}

#[test]
fn a_chat_with_asset_repository_commits_is_offered_every_merge() {
    let app_work = |commits| crate::AppWorktreeWork {
        manual_integration_reasons: Vec::new(),
        repository: "our-apps".to_owned(),
        commits,
        uncommitted: false,
        head_oid: Some("2".repeat(40)),
        base_oid: Some("3".repeat(40)),
        changed_paths: vec!["hello/src/main.rs".to_owned()],
        path: PathBuf::from("/workspace/our-apps"),
        clone: PathBuf::from("/clones/our-apps"),
        base_branch: "main".to_owned(),
    };
    let offered = |eligibility: HotReloadEligibility,
                   commits: usize,
                   candidate: Option<&FrozenCandidate>,
                   request: CandidateRequest| {
        candidate_action_for_state(
            true,
            &WorkspaceAssessment {
                root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                    paths: Vec::new(),
                },
                head_oid: "1".repeat(40),
                proposal_base_oid: "0".repeat(40),
                dirty: false,
                changed_paths: Vec::new(),
                eligibility,
                base_advance: BaseAdvance::Commits(0),
                app_work: vec![app_work(commits)],
            },
            BuildReadiness::Ready,
            candidate,
            None,
            None,
            request,
        )
    };
    let previewing = FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: Some("preview".to_owned()),
        revision_oid: "1".repeat(40),
        base_oid: "0".repeat(40),
        previewed: true,
        activation_token: Some("token".to_owned()),
        activation_build_id: Some("b".repeat(40)),
        approved: false,
        proposal_id: None,
    };
    let stable = HotReloadEligibility::MergeWithoutPreview {
        source_refusal: None,
        stable_paths: vec!["src/compositor.rs".to_owned()],
    };
    for (eligibility, candidate, request, expected) in [
        (
            HotReloadEligibility::HotReloadable,
            None,
            CandidateRequest::Ordinary,
            Some(CandidateAction::Try),
        ),
        (
            HotReloadEligibility::HotReloadable,
            None,
            CandidateRequest::UnreviewedMerge,
            Some(CandidateAction::MergeUnreviewed),
        ),
        (
            HotReloadEligibility::HotReloadable,
            None,
            CandidateRequest::AutomaticMerge,
            Some(CandidateAction::MergeUnreviewed),
        ),
        (
            HotReloadEligibility::HotReloadable,
            Some(&previewing),
            CandidateRequest::Ordinary,
            Some(CandidateAction::Approve),
        ),
        (
            HotReloadEligibility::DocumentationOnly,
            None,
            CandidateRequest::Ordinary,
            Some(CandidateAction::MergeDocumentation),
        ),
        (
            stable,
            None,
            CandidateRequest::Ordinary,
            Some(CandidateAction::MergeUnreviewed),
        ),
    ] {
        assert_eq!(
            offered(eligibility.clone(), 0, candidate, request),
            expected,
            "{eligibility:?} {request:?} without app commits"
        );
        assert_eq!(
            offered(eligibility.clone(), 2, candidate, request),
            expected,
            "{eligibility:?} {request:?} with app commits"
        );
    }
}

#[test]
fn try_action_requires_the_exact_head_build_before_it_is_enabled() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
        eligibility: HotReloadEligibility::HotReloadable,
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        None
    );
    let build_required = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Required,
        false,
        None,
        None,
        None,
    )
    .expect("the missing proof keeps Try visible with an explanation");
    assert!(build_required.contains("exact commit"), "{build_required}");
    assert!(
        build_required.contains("run make check"),
        "{build_required}"
    );
    let build_running = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Required,
        true,
        None,
        None,
        None,
    )
    .expect("the running build keeps Try visible with an explanation");
    assert!(build_running.contains("still running"), "{build_running}");
    assert!(
        build_running.contains("Wait for it to finish"),
        "{build_running}"
    );
    assert!(
        !build_running.contains("run make check"),
        "a build that is already running must not be requested again: {build_running}"
    );
    assert_eq!(
        blocked_try_reason_for_state(
            false,
            &workspace,
            BuildReadiness::Required,
            true,
            None,
            None,
            None,
        ),
        None,
        "candidate controls stay hidden while the chat is working"
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        Some(CandidateAction::Try)
    );
    assert_eq!(
        blocked_try_reason_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            false,
            None,
            None,
            None,
        ),
        None,
        "an enabled Try needs no disabled explanation"
    );

    let preview = FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: Some("2".repeat(64)),
        revision_oid: workspace.head_oid.clone(),
        base_oid: workspace.proposal_base_oid.clone(),
        previewed: true,
        activation_token: Some("token".to_owned()),
        activation_build_id: Some("b".repeat(40)),
        approved: false,
        proposal_id: None,
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            Some(&preview),
            None,
            None,
            CandidateRequest::Ordinary,
        ),
        Some(CandidateAction::Approve),
        "a frozen active preview remains approvable if later build outputs change"
    );

    let mut released = preview.clone();
    release_preview_activation(&mut released);
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            Some(&released),
            None,
            None,
            CandidateRequest::Ordinary,
        ),
        Some(CandidateAction::Try),
        "releasing a stale preview claim returns Try so Super+W can be followed by another Try"
    );
    assert!(
        !candidate_claims_active_preview(&released),
        "a released claim must not keep drawing Approve"
    );
}

#[test]
fn a_blocked_try_is_visible_but_absorbs_every_press_without_becoming_a_button() {
    let area = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let center = (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
    let blocked = candidate_control_target(
        &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
        center,
        None,
        true,
    )
    .expect("the visible disabled control owns its drawn area");
    assert_eq!(blocked, ClickTarget::BlockedTry);
    assert!(!blocked.is_button(), "disabled Try is never actionable");
    assert_eq!(
        press_outcome(Some(blocked), true),
        PressOutcome::Click,
        "the disabled control absorbs the press instead of dragging or maximizing the window"
    );

    assert_eq!(
        candidate_control_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            Some(CandidateAction::Try),
            true
        ),
        Some(ClickTarget::Candidate(CandidateAction::Try)),
        "the original enabled Try behavior wins whenever the host authorizes it"
    );
    assert_eq!(
        candidate_control_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            (f64::from(area.x - 1), f64::from(area.y)),
            None,
            true,
        ),
        None,
        "only the drawn disabled control owns a press"
    );
}

#[test]
fn the_size_warning_is_attached_to_but_distinct_from_the_candidate_action() {
    let action = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let advisory = header_candidate_advisory_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    assert_eq!(advisory.x, action.x);
    assert_eq!(advisory.width, action.width);
    assert_eq!(
        advisory.y + advisory.height + HEADER_CANDIDATE_ADVISORY_GAP,
        action.y
    );
    let center = (
        f64::from(advisory.x + advisory.width / 2),
        f64::from(advisory.y + advisory.height / 2),
    );
    assert_eq!(
        candidate_advisory_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            true
        ),
        Some(ClickTarget::CandidateAdvisory)
    );
    assert!(ClickTarget::CandidateAdvisory.is_button());
    assert_eq!(
        candidate_advisory_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            false
        ),
        None
    );
    assert_eq!(
        candidate_control_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            Some(CandidateAction::Try),
            false
        ),
        None,
        "opening warning details cannot trigger the adjacent candidate action"
    );
}

/// Shift overrides a candidate control to merge an accepted revision without preview, both when
/// Try is offered and when preview is blocked for this session.
#[test]
fn holding_shift_turns_the_candidate_control_into_an_unreviewed_merge() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
        eligibility: HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 34,
                state_schema: 23,
            },
            running: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 33,
                state_schema: 22,
            },
        },
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary,
        ),
        None,
        "an ordinary press must never authorize an activation that can only fail"
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        Some(CandidateAction::MergeUnreviewed),
        "the held modifier asks for the merge itself, which nothing about the mismatch stops"
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        None,
        "a merge without a preview still rests on the gate's exact attestation"
    );
    assert_eq!(
        candidate_action_for_state(
            false,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        None,
        "a busy chat draws no candidate action, held modifier or not"
    );
    let queued = FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: None,
        revision_oid: workspace.head_oid.clone(),
        base_oid: workspace.proposal_base_oid.clone(),
        previewed: false,
        activation_token: None,
        activation_build_id: None,
        approved: true,
        proposal_id: Some("proposal-1".to_owned()),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            Some(&queued),
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        None,
        "an approved revision is drawn as queued rather than offered again"
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::UnreviewedMerge,
        ),
        Some(CandidateAction::UseAsMergeRepair),
        "a chat bound to a merge repair answers with its repair control alone, and the override never reaches that decision"
    );

    // Cancelling a merge must clear proposal_id so the control offers the revision again and
    // only a fresh submission reopens the withdrawal record.
    let mut cancelled = queued.clone();
    release_merge_approval(&mut cancelled);
    assert_eq!(cancelled.proposal_id, None);
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            Some(&cancelled),
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        Some(CandidateAction::MergeUnreviewed),
        "a cancelled merge is offered again rather than left as a control that can only fail"
    );

    // The disabled control's own explanation is where the person learns
    // that the modifier exists, and it says so only while it would act.
    let offered = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Ready,
        false,
        None,
        None,
        Some(CandidateAction::MergeUnreviewed),
    )
    .expect("the incompatible preview keeps a disabled control with its reason");
    assert!(offered.contains("desktop API 34"), "{offered}");
    assert!(offered.contains(UNREVIEWED_MERGE_HINT), "{offered}");
    assert!(offered.contains("Hold Shift"), "{offered}");
    assert!(offered.contains("Merge untested"), "{offered}");
    let unbuilt = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Required,
        false,
        None,
        None,
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
    )
    .expect("an unbuilt mismatch still explains itself");
    assert!(
        !unbuilt.contains(UNREVIEWED_MERGE_HINT) && !unbuilt.contains("Hold Shift"),
        "a control the modifier cannot enable must not promise the live override: {unbuilt}"
    );
    assert!(
        unbuilt.contains("has not passed the authoritative check")
            && unbuilt.contains("run make check")
            && unbuilt.contains("Merge untested"),
        "an unbuilt mismatch names the gate as what the merge is missing: {unbuilt}"
    );

    // Shift skips preview on an accepted Try revision; an already-running preview keeps Approve
    // (already seen), and stable-boundary already offers Merge untested.
    let previewable = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        eligibility: HotReloadEligibility::HotReloadable,
        ..workspace.clone()
    };
    let previewable_offer = |readiness, candidate: Option<&FrozenCandidate>, request| {
        candidate_action_for_state(
            true,
            &previewable,
            readiness,
            candidate,
            None,
            None,
            request,
        )
    };
    assert_eq!(
        previewable_offer(BuildReadiness::Ready, None, CandidateRequest::Ordinary),
        Some(CandidateAction::Try),
        "an ordinary press is still offered the preview"
    );
    assert_eq!(
        previewable_offer(
            BuildReadiness::Ready,
            None,
            CandidateRequest::UnreviewedMerge
        ),
        Some(CandidateAction::MergeUnreviewed),
        "the held modifier skips a preview this session could have shown"
    );
    assert_eq!(
        previewable_offer(
            BuildReadiness::Required,
            None,
            CandidateRequest::UnreviewedMerge
        ),
        None,
        "skipping the preview still rests on the gate's exact attestation"
    );
    let released = FrozenCandidate {
        candidate_id: Some("a".repeat(64)),
        approved: false,
        proposal_id: None,
        ..queued.clone()
    };
    assert_eq!(
        previewable_offer(
            BuildReadiness::Ready,
            Some(&released),
            CandidateRequest::UnreviewedMerge
        ),
        Some(CandidateAction::MergeUnreviewed),
        "a preview published earlier and no longer running can still be skipped"
    );
    let running = FrozenCandidate {
        previewed: true,
        activation_token: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
        activation_build_id: Some("b".repeat(40)),
        ..released.clone()
    };
    for request in [
        CandidateRequest::Ordinary,
        CandidateRequest::UnreviewedMerge,
    ] {
        assert_eq!(
            previewable_offer(BuildReadiness::Ready, Some(&running), request),
            Some(CandidateAction::Approve),
            "a running preview is approved as seen, held modifier or not"
        );
    }
    assert_eq!(
        candidate_action_for_state(
            true,
            &previewable,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::UnreviewedMerge,
        ),
        Some(CandidateAction::UseAsMergeRepair),
        "a repair chat keeps its own control; the override adds nothing to it"
    );
    let stable = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        eligibility: HotReloadEligibility::MergeWithoutPreview {
            source_refusal: None,
            stable_paths: vec!["src/compositor.rs".to_owned()],
        },
        ..workspace.clone()
    };
    for request in [
        CandidateRequest::Ordinary,
        CandidateRequest::UnreviewedMerge,
    ] {
        assert_eq!(
            candidate_action_for_state(
                true,
                &stable,
                BuildReadiness::Ready,
                None,
                None,
                None,
                request,
            ),
            Some(CandidateAction::MergeUnreviewed),
            "a stable-boundary revision needs no held modifier to be merged"
        );
    }
    let manual = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        eligibility: HotReloadEligibility::ManualRequired {
            reasons: vec!["a symlink cannot be previewed".to_owned()],
        },
        ..workspace.clone()
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &manual,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::UnreviewedMerge,
        ),
        None,
        "a revision the merge manager could never integrate stays unoffered"
    );

    // Held, the control is an ordinary button: it answers a press as the
    // merge, and the semantic label follows the action it took.
    let area = header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
    let center = (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
    assert_eq!(
        candidate_control_target(
            &HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            center,
            Some(CandidateAction::MergeUnreviewed),
            true,
        ),
        Some(ClickTarget::Candidate(CandidateAction::MergeUnreviewed)),
        "the held control owns its own press rather than absorbing it"
    );
    assert!(ClickTarget::Candidate(CandidateAction::MergeUnreviewed).is_button());
}

#[test]
fn a_current_base_protocol_mismatch_names_both_sides_and_the_canonical_restart() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["apps/notepad/src/main.rs".to_owned()],
        eligibility: HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 34,
                state_schema: 23,
            },
            running: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 33,
                state_schema: 22,
            },
        },
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    let reason = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Ready,
        false,
        None,
        None,
        None,
    )
    .expect("the incompatible preview keeps a disabled Try");
    for expected in [
        "Candidate: desktop API 34, state schema 23.",
        "Running SeedDesk: desktop API 33, state schema 22.",
        "already has the current base",
        "Restart SeedDesk",
        "Mutator title bar",
    ] {
        assert!(
            reason.contains(expected),
            "missing {expected:?} in {reason:?}"
        );
    }
    assert!(
        !reason.contains("make check"),
        "an app-only rebuild cannot repair a protocol the current base already carries: {reason}"
    );

    let font = test_font();
    let (card, lines) = blocked_try_tooltip_layout(
        header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
        &font,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        &reason,
    );
    assert_eq!(
        lines.join(" "),
        reason,
        "the tooltip draws the exact reason"
    );
    assert!(card.x >= 0 && card.y >= 0);
    assert!(card.x + card.width <= i32::try_from(INITIAL_WIDTH).unwrap());
    assert!(card.y + card.height <= i32::try_from(INITIAL_HEIGHT).unwrap());
}

/// When unbuilt and mismatched, the explanation must name the missing gate so "another build
/// cannot fix the mismatch" does not read as "never build".
#[test]
fn an_unbuilt_mismatch_at_the_current_base_names_the_gate_the_merge_is_missing() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
        eligibility: HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 34,
                state_schema: 23,
            },
            running: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 33,
                state_schema: 22,
            },
        },
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    let unbuilt = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Required,
        false,
        None,
        None,
        None,
    )
    .expect("an unbuilt mismatch keeps a disabled Try with its reason");
    for expected in [
        "Candidate: desktop API 34, state schema 23.",
        "another build cannot fix the mismatch",
        "Restart SeedDesk in the Mutator title bar",
        "has not passed the authoritative check",
        "run make check after committing every intended change",
        "Merge untested",
    ] {
        assert!(
            unbuilt.contains(expected),
            "missing {expected:?} in {unbuilt:?}"
        );
    }
    assert!(
        !unbuilt.contains(UNREVIEWED_MERGE_HINT),
        "the live override is promised only while it would act: {unbuilt}"
    );

    let running = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Required,
        true,
        None,
        None,
        None,
    )
    .expect("a running build keeps a disabled Try with its reason");
    for expected in [
        "this build cannot fix the mismatch",
        "still running",
        "wait for it to finish",
        "Merge untested",
    ] {
        assert!(
            running.contains(expected),
            "missing {expected:?} in {running:?}"
        );
    }
    assert!(
        !running.contains("run make check"),
        "a build that is already running must not be requested again: {running}"
    );
    assert!(!running.contains(UNREVIEWED_MERGE_HINT), "{running}");

    let font = test_font();
    for reason in [&unbuilt, &running] {
        let (card, lines) = blocked_try_tooltip_layout(
            header_action_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH),
            &font,
            INITIAL_WIDTH,
            INITIAL_HEIGHT,
            reason,
        );
        assert_eq!(
            lines.join(" "),
            *reason,
            "the tooltip draws the exact reason"
        );
        assert!(card.x >= 0 && card.y >= 0);
        assert!(card.x + card.width <= i32::try_from(INITIAL_WIDTH).unwrap());
        assert!(card.y + card.height <= i32::try_from(INITIAL_HEIGHT).unwrap());
    }
}

#[test]
fn a_stale_protocol_mismatch_tells_the_person_to_wait_for_the_chat_update() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["crates/seeddesk-desktop/src/main.rs".to_owned()],
        eligibility: HotReloadEligibility::PreviewIncompatible {
            candidate: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 32,
                state_schema: 21,
            },
            running: DesktopProtocolCompatibility {
                contract_key: Some(seeddesk_desktop_contract::current()),
                api_version: 33,
                state_schema: 22,
            },
        },
        base_advance: BaseAdvance::Commits(2),
        app_work: Vec::new(),
    };
    let reason = blocked_try_reason_for_state(
        true,
        &workspace,
        BuildReadiness::Ready,
        false,
        None,
        None,
        None,
    )
    .expect("the stale preview keeps a disabled Try");
    assert!(reason.contains("behind its current base"), "{reason}");
    assert!(
        reason.contains("updates the chat and rebuilds it"),
        "{reason}"
    );
    assert!(!reason.contains("sudo make run"), "{reason}");
}

#[test]
fn stable_boundary_workspace_offers_merge_unreviewed_instead_of_try() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["src/compositor.rs".to_owned()],
        eligibility: HotReloadEligibility::MergeWithoutPreview {
            source_refusal: None,
            stable_paths: vec!["src/compositor.rs".to_owned()],
        },
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        None,
        "an untested merge still requires the brokered gate on the exact head"
    );
    assert_eq!(
        candidate_action_for_state(
            false,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        None,
        "a busy chat draws no candidate action"
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        Some(CandidateAction::MergeUnreviewed)
    );

    let queued = FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: None,
        revision_oid: workspace.head_oid.clone(),
        base_oid: workspace.proposal_base_oid.clone(),
        previewed: false,
        activation_token: None,
        activation_build_id: None,
        approved: true,
        proposal_id: Some("proposal-1".to_owned()),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            Some(&queued),
            None,
            None,
            CandidateRequest::Ordinary,
        ),
        None,
        "an approved untested merge is drawn as queued, not as another button"
    );

    let identity = "0000000000000000000000000000000f";
    let chat_id = format!("mutator/{identity}/chat-3");
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![test_proposal(&chat_id, ProposalStatus::Queued)];
    assert_eq!(
        displayed_candidate_action(None, Some(&snapshot), identity),
        Some(CandidateAction::CancelMerge),
        "a still-queued proposal is the header control even without a host offer"
    );
    assert_eq!(
        displayed_candidate_action(
            Some(CandidateAction::MergeUnreviewed),
            Some(&snapshot),
            identity
        ),
        Some(CandidateAction::CancelMerge),
        "taking the queued work back outranks submitting it again"
    );

    snapshot.proposals = vec![test_proposal(
        &chat_id,
        ProposalStatus::Integrated {
            integration_oid: "b".repeat(40),
        },
    )];
    assert_eq!(
        displayed_candidate_action(None, Some(&snapshot), identity),
        None,
        "a merged proposal can no longer be cancelled"
    );
    snapshot.proposals = vec![test_proposal(&chat_id, ProposalStatus::Integrating)];
    assert_eq!(
        displayed_candidate_action(None, Some(&snapshot), identity),
        None,
        "work the manager has already picked up is no longer cancellable"
    );
    assert_eq!(CandidateAction::CancelMerge.label(), "Cancel merge");
    assert_eq!(
        BUILD_PREVIEW_LABEL, "Build preview",
        "the Try control's name where its press builds the preview's runtime first"
    );
}

#[test]
fn markdown_only_workspace_offers_merge_documentation_without_try() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["docs/EXACT.md".to_owned()],
        eligibility: HotReloadEligibility::DocumentationOnly,
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        None
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        Some(CandidateAction::MergeDocumentation)
    );
    assert_eq!(
        candidate_action_for_state(
            false,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary
        ),
        None,
        "a busy chat offers no merge action"
    );
}

#[test]
fn broker_gated_repair_chat_offers_only_use_as_merge_repair() {
    let workspace = WorkspaceAssessment {
        root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::Known {
            paths: Vec::new(),
        },
        head_oid: "1".repeat(40),
        proposal_base_oid: "0".repeat(40),
        dirty: false,
        changed_paths: vec!["src/compositor.rs".to_owned()],
        eligibility: HotReloadEligibility::MergeWithoutPreview {
            source_refusal: None,
            stable_paths: vec!["src/compositor.rs".to_owned()],
        },
        base_advance: BaseAdvance::Commits(0),
        app_work: Vec::new(),
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Required,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        None
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        Some(CandidateAction::UseAsMergeRepair)
    );
    assert_eq!(
        candidate_action_for_state(
            false,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        None
    );
    assert_eq!(
        candidate_action_for_state(
            true,
            &workspace,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Concluded),
            CandidateRequest::Ordinary,
        ),
        None,
        "a repair action disappears as soon as the manager accepts or otherwise concludes it"
    );

    let mut dirty = workspace.clone();
    dirty.dirty = true;
    dirty.eligibility = HotReloadEligibility::CommitRequired;
    assert_eq!(
        candidate_action_for_state(
            true,
            &dirty,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        None,
        "a stale gate attestation must not offer a dirty repair worktree"
    );

    let mut manual = workspace;
    manual.eligibility = HotReloadEligibility::ManualRequired {
        reasons: vec!["proposal contains a non-regular tree entry".to_owned()],
    };
    assert_eq!(
        candidate_action_for_state(
            true,
            &manual,
            BuildReadiness::Ready,
            None,
            None,
            Some(MergeRepairState::Pending),
            CandidateRequest::Ordinary,
        ),
        None,
        "a broker gate does not override the manager's mechanical input rules"
    );
}

#[test]
fn larger_typography_keeps_restart_and_path_targets_in_their_drawn_bands() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(Snapshot::default());
        }
    }
    let _restore = Restore;
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        let restart = header_restart_area(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH);
        assert!(restart.y + restart.height <= header_action_top());
        let path_baseline = themed_metric(|s| s.header.worktree_path_baseline);
        assert!(header_worktree_path_hit_top() <= path_baseline);
        assert!(path_baseline < header_worktree_path_hit_top() + header_worktree_path_hit_height());
        let point = (
            f64::from(restart.x + restart.width / 2),
            f64::from(restart.y + restart.height / 2),
        );
        assert_eq!(
            restart_control_target(
                point,
                DEFAULT_SIDEBAR_WIDTH,
                INITIAL_WIDTH,
                Some(RestartControlState::Ready)
            ),
            Some(ClickTarget::RestartSeedDesk)
        );
    }
}

#[test]
fn the_settings_header_says_what_the_open_page_is_about() {
    use seeddesk_locale::{presentation::with_preferences, Language, Preferences};
    for language in [Language::English, Language::German] {
        with_preferences(
            &Preferences {
                language,
                ..Preferences::default()
            },
            || {
                let details = [
                    SettingsPage::General,
                    SettingsPage::Storage,
                    SettingsPage::Providers,
                    SettingsPage::Backup,
                    SettingsPage::Servers,
                ]
                .map(settings_header_detail);
                for (at, detail) in details.iter().enumerate() {
                    assert!(!details[..at].contains(detail), "two pages say {detail:?}");
                }
            },
        );
    }
    assert_eq!(
        settings_header_detail(SettingsPage::General),
        "Extra read-only directories for every chat sandbox (absolute or ~/…)"
    );
    assert_eq!(
        settings_header_detail(SettingsPage::Servers),
        "Other Linux computers that run Test Jobs for this one"
    );
}

#[test]
fn header_lines_stay_inside_the_header_at_every_text_size() {
    use seeddesk_ui::appearance::{metric, TextSize};
    for size in TextSize::CHECKED {
        let _restore = crate::frontend::headless::RestoreAppearance::with_text_size(size);
        let width = 1600;
        let layout = HeaderLayout::new(DEFAULT_SIDEBAR_WIDTH, width);
        let (_, baseline) = header_detail_origin(DEFAULT_SIDEBAR_WIDTH, width);
        assert!(baseline < layout.bottom, "{}", size.label());
        if layout.information_top.is_none() {
            assert_eq!(baseline, metric(96), "{}", size.label());
            assert!(baseline - header_title_baseline() >= metric(20));
        }
        // A button's label, seven tenths of its size tall, is as near the
        // middle of the button at each size as it is at the designed one.
        let button = layout.point();
        let label = themed_text(|typography| typography.header.button) * 0.7;
        let middle = metric(23) as f32 - label / 2.0;
        assert!(
            (middle - button.height as f32 / 2.0).abs() <= metric(3) as f32,
            "{}: a label around {middle} in {button:?}",
            size.label()
        );
    }
}
