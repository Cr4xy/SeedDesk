use super::*;
use crate::frontend::headless::{HeadlessMutator, RestoreAppearance};

fn consent_lines_text(lines: &[(String, i32, f32, Color)]) -> String {
    lines
        .iter()
        .map(|(text, _, _, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn host_change_notices_jump_the_status_rotation_without_racing_an_older_snapshot() {
    let mut noticed = VecDeque::from([
        "pending".to_owned(),
        "changed".to_owned(),
        "missing".to_owned(),
    ]);
    let chats = [("unchanged", false), ("changed", false), ("pending", true)];

    assert_eq!(
        noticed_host_probe_visits(&mut noticed, |id| chats
            .iter()
            .enumerate()
            .find(|(_, (known, _))| *known == id)
            .map(|(index, (_, pending))| (index, *pending))),
        vec![1]
    );
    assert_eq!(
        noticed,
        VecDeque::from(["pending".to_owned()]),
        "an unknown chat is spent, while an older in-flight read keeps its notice"
    );

    let caught_up = [("unchanged", false), ("changed", false), ("pending", false)];
    assert_eq!(
        noticed_host_probe_visits(&mut noticed, |id| caught_up
            .iter()
            .enumerate()
            .find(|(_, (known, _))| *known == id)
            .map(|(index, (_, pending))| (index, *pending))),
        vec![2]
    );
    assert!(noticed.is_empty());
}

#[test]
fn diagnostic_consent_controls_stay_inside_the_trusted_card() {
    for (width, height) in [(640, 480), (INITIAL_WIDTH, INITIAL_HEIGHT), (1600, 900)] {
        let layout = diagnostic_consent_layout(width, height);
        let frame = Area {
            x: 0,
            y: 0,
            width: i32::try_from(width).unwrap(),
            height: i32::try_from(height).unwrap(),
        };
        for area in [layout.card, layout.review, layout.share, layout.deny] {
            assert!(area.width > 0 && area.height > 0);
            assert!(frame.contains(f64::from(area.x), f64::from(area.y)));
            assert!(area.x + area.width <= frame.width && area.y + area.height <= frame.height);
        }
        for button in [layout.review, layout.share, layout.deny] {
            let (x, y) = middle(button);
            assert!(layout.card.contains(x, y));
        }
        assert!(layout.review.x + layout.review.width <= layout.share.x);
        assert!(layout.share.x + layout.share.width <= layout.deny.x);

        let soak = soak_consent_layout(width, height);
        assert_eq!(soak.card, layout.card);
        assert_eq!(soak.start.x, layout.review.x);
        assert_eq!(soak.start.y, layout.review.y);
        assert_eq!(
            soak.start.x + soak.start.width,
            layout.share.x + layout.share.width
        );
        assert_eq!(soak.deny, layout.deny);
        assert!(soak.start.x + soak.start.width <= soak.deny.x);
    }
    assert!(
        diagnostic_consent_layout(640, 480).card.x < DEFAULT_SIDEBAR_WIDTH,
        "the minimum-size permission card must use the full trusted window"
    );
    assert_eq!(
        diagnostic_consent_key_target(Keysym::s),
        None,
        "typing must never approve a diagnostic request that appeared asynchronously"
    );
    assert_eq!(
        diagnostic_consent_key_target(Keysym::r),
        Some(ClickTarget::ReviewDiagnostic)
    );
    assert_eq!(
        diagnostic_consent_key_target(Keysym::d),
        Some(ClickTarget::DenyDiagnostic)
    );
    for typed in [Keysym::s, Keysym::S, Keysym::Return, Keysym::y] {
        assert_eq!(
            soak_consent_key_target(typed),
            None,
            "typing must never start a resource-intensive soak that appeared asynchronously"
        );
    }
    assert_eq!(
        soak_consent_key_target(Keysym::Escape),
        Some(ClickTarget::DenySoak),
        "Escape may only reduce authority"
    );

    let denied = DiagnosticTurnBinding {
        backend: Backend::Codex,
        model: AgentModel::CodexSol,
        turn_epoch: 7,
    };
    let mut held = Some(denied);
    assert!(diagnostic_turn_is_denied(&mut held, denied));
    assert!(!diagnostic_turn_is_denied(
        &mut held,
        DiagnosticTurnBinding {
            turn_epoch: 8,
            ..denied
        }
    ));
    assert_eq!(held, None, "a later turn may make one new request");
}

#[test]
fn the_prepare_chat_card_draws_the_opening_and_lights_its_button_once_seen() {
    let font = test_font();
    let (width, height) = (1280_u32, 800_u32);
    let consent = prepared_chat_consent_projection(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        "Take the second half of the plan and implement it.",
        2_000,
    );
    let layout = prepared_chat_consent_layout(DEFAULT_SIDEBAR_WIDTH, width, height);
    let drawn = |presentation| {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width as i32, height as i32, 1.0);
        render_prepared_chat_consent(
            &mut canvas,
            DEFAULT_SIDEBAR_WIDTH,
            width,
            height,
            &font,
            &consent,
            presentation,
            0,
        );
        pixels
    };
    let lit = drawn(PreparedChatConsentPresentation::Presented);
    let unlit = drawn(PreparedChatConsentPresentation::Unpresented);
    let opaque = |pixels: &[u8], color: Color| {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| **pixel == [color.2, color.1, color.0, 255])
            .count()
    };

    // The opening is the question, so it is on the card as text: glyphs
    // are antialiased, so what proves them is ink over the card's own
    // fill rather than any one exact colour.
    let card_fill = themed(|palette| palette.card.fill);
    let opening_pixels = lit
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(index, pixel)| {
            let x = i32::try_from(index % width as usize).unwrap_or(0);
            let y = i32::try_from(index / width as usize).unwrap_or(0);
            ApprovalBody::viewport(layout.card, layout.create).contains(f64::from(x), f64::from(y))
                && **pixel != [card_fill.2, card_fill.1, card_fill.0, 255]
        })
        .count();
    assert!(
        opening_pixels > 200,
        "the requested opening was not drawn on its card: {opening_pixels}"
    );

    // Until the card has been displayed the button says so and is drawn
    // dead, which is the same state that refuses a press.
    let confirm = themed(|palette| palette.overlays.prepare_chat_confirm);
    assert!(opaque(&lit, confirm) > 400);
    assert_eq!(opaque(&unlit, confirm), 0);
    assert!(opaque(&unlit, themed(|palette| palette.overlays.consent_preparing)) > 400);
    // Declining is always available.
    let deny = themed(|palette| palette.overlays.consent_deny);
    assert!(opaque(&lit, deny) > 400);
    assert!(opaque(&unlit, deny) > 400);
}

#[test]
fn the_prepare_chat_card_names_each_opening_and_its_own_fleet() {
    let additional = PreparedChatLaunch {
        agent: ChatAgent::chosen(AgentModel::CodexSol),
        fleet: PreparedFleet {
            own: 2,
            also: vec![FleetEntry {
                agent: ChatAgent::Mixed,
                chats: 1,
            }],
        },
        opening: "Prototype the second, visually distinct approach.".to_owned(),
    };
    let consent = prepared_chat_consent_projection_for_launches(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        PreparedFleet::default(),
        "Audit the transaction and recovery boundary.",
        std::slice::from_ref(&additional),
        2_000,
    );

    assert_eq!(consent.launch_count(), 2);
    assert_eq!(consent.total_chats(), 4);
    let body = prepared_chat_consent_body(
        &test_font(),
        DEFAULT_SIDEBAR_WIDTH,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        &consent,
        true,
        0,
    );
    let shown = consent_lines_text(&body.lines);
    for exact in [
        "Opening 1 · 1 × Claude Opus 5",
        "Audit the transaction and recovery boundary.",
        "Opening 2 · 2 × Codex gpt-5.6-sol · 1 × Mixed",
        "Prototype the second, visually distinct approach.",
    ] {
        assert!(shown.contains(exact), "{exact:?} is missing from {shown:?}");
    }
}

#[test]
fn a_prepare_chat_press_has_a_sidebar_row_before_its_deferred_record_is_ready() {
    let (_temporary, store) = test_chat_store();
    let source = "0123456789abcdef0123456789abcdef";
    let request = "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e";
    let identity = prepared_chat_target_identity_at(source, request, 0);
    let storage = Path::new("/tmp/seeddesk-immediate-row-test");
    let entry = prepared_chat_placeholder_entry(
        &store,
        storage,
        source,
        request,
        identity.clone(),
        42,
        ChatAgent::chosen(AgentModel::CodexSol),
        None,
        "Investigate the slow Prepare-chat interaction.",
    );

    assert_eq!(entry.identity(), identity);
    assert_eq!(
        entry.chat.title(),
        "Investigate the slow Prepare-chat interaction."
    );
    assert_eq!(entry.chat.spawned_by.as_deref(), Some(source));
    assert_eq!(entry.shared.branch, format!("mutator/{identity}/chat-42"));
    assert_eq!(
        entry.shared.worktree,
        storage.join(format!("chat-42-{identity}"))
    );
    assert!(!entry.shared.workspace_present);
    assert!(matches!(
        &entry.shared.liveness,
        SharedLiveness::PreparedChatPending {
            source_chat,
            request_id,
        } if source_chat == source && request_id == request
    ));
    assert!(entry.shared.liveness.is_settling());
    assert!(entry.shared.liveness.status_line().0.contains("Preparing"));
    assert!(
        !store.log_path(&identity).exists(),
        "the immediate row must not masquerade as a durable chat"
    );
}

#[test]
fn a_prepare_chat_click_closes_its_card_before_the_host_finishes() {
    let (_temporary, store) = test_chat_store();
    let identity = "00000000000000000000000000000074";
    drop(
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap(),
    );
    let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
    let mut entry = shared_entry_from_log(&store, loaded);
    let request_id = "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e";
    entry.shared.pending_prepared_chat = Some(prepared_chat_consent_projection(
        request_id.to_owned(),
        ChatAgent::chosen(AgentModel::CodexSol),
        "Continue this work in a separate chat.",
        2_000,
    ));

    assert!(entry.shared.unanswered_prepared_chat().is_some());
    assert!(entry.awaits_trusted_decision());
    assert!(entry.shared.begin_prepared_chat_answer(request_id));
    assert!(
        entry.shared.pending_prepared_chat.is_some(),
        "the immediate projection must not pretend the host committed the decision"
    );
    assert!(
        entry.shared.unanswered_prepared_chat().is_none(),
        "the answered card must leave the active view on the click itself"
    );
    assert!(
        !entry.awaits_trusted_decision(),
        "the answered card must also release its sidebar and attention marker"
    );
    assert_eq!(
        chat_leading_indicator(
            entry.awaits_trusted_decision(),
            false,
            false,
            false,
            false,
            false,
        ),
        ChatLeadingIndicator::Status
    );
    assert!(entry.shared.finish_prepared_chat_answer(request_id));
    assert!(
        entry.shared.unanswered_prepared_chat().is_some(),
        "a failed host command must restore the unchanged card"
    );
    assert!(entry.awaits_trusted_decision());

    let decision = ChatHostWireCommand::PreparedChatDecision {
        prepared_chat_request_id: request_id.to_owned(),
        decision: PreparedChatDecisionWire::Create { chat_id: 9 },
    };
    let failed_response: Result<ChatHostWireResponse> =
        Err(anyhow::anyhow!("the test host did not answer"));
    assert!(settle_frontend_host_operation(
        &mut BTreeMap::new(),
        &decision,
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        &failed_response,
    ));
}

#[test]
fn the_prepare_chat_card_is_pointer_only_and_reads_at_every_window_size() {
    let font = test_font();
    let widest_fleet = PreparedFleet {
        own: 1,
        also: AgentModel::ALL
            .into_iter()
            .skip(1)
            // The batch's own chat and the mixed one take the other two places.
            .take(crate::MAX_PREPARED_FLEET_CHATS - 2)
            .map(|model| FleetEntry {
                agent: ChatAgent::chosen(model),
                chats: 1,
            })
            .chain(std::iter::once(FleetEntry {
                agent: ChatAgent::Mixed,
                chats: 1,
            }))
            .collect(),
    };
    validate_prepared_chat_fleet(ChatAgent::chosen(AgentModel::CodexSol), &widest_fleet).unwrap();
    for (width, height) in [(640, 480), (1280, 800), (2560, 1440)] {
        let layout = prepared_chat_consent_layout(DEFAULT_SIDEBAR_WIDTH, width, height);
        for button in [layout.create, layout.cancel] {
            let (x, y) = middle(button);
            assert!(layout.card.contains(x, y));
        }
        assert!(layout.create.x + layout.create.width <= layout.cancel.x);
        let viewport = ApprovalBody::viewport(layout.card, layout.create);
        assert!(viewport.y > layout.card.y);
        assert!(viewport.y + viewport.height < layout.create.y);
        let consent = prepared_chat_consent_projection_for_launches(
            "request".to_owned(),
            ChatAgent::chosen(AgentModel::CodexSol),
            widest_fleet.clone(),
            "An exact bounded opening preview",
            &[],
            2000,
        );
        let body = prepared_chat_consent_body(
            &font,
            DEFAULT_SIDEBAR_WIDTH,
            width,
            height,
            &consent,
            true,
            0,
        );
        assert!(body.lines.len() >= 5);
        assert_eq!(body.viewport, viewport);
    }
    assert!(
        prepared_chat_consent_layout(DEFAULT_SIDEBAR_WIDTH, 640, 480).card.x >= DEFAULT_SIDEBAR_WIDTH,
        "the request card must leave the sidebar visible so another pending card stays discoverable"
    );
    for typed in [Keysym::p, Keysym::P, Keysym::y, Keysym::Return, Keysym::c] {
        assert_eq!(
            prepared_chat_consent_key_target(typed),
            None,
            "typing must never prepare a chat that a card asked about asynchronously"
        );
    }
    assert_eq!(
        prepared_chat_consent_key_target(Keysym::Escape),
        Some(ClickTarget::CancelPreparedChat)
    );
}

#[test]
fn mutator_frame_layout_handles_fractional_scale_without_padding_math() {
    let layout = mutator_frame_layout(2024, 847, 1.7).unwrap();
    assert_eq!((layout.device_width, layout.device_height), (3441, 1440));
    assert_eq!(layout.stride, 3441 * 4);
    assert_eq!(layout.bytes, 3441_usize * 1440 * 4);
}

#[test]
fn retained_render_pool_budget_counts_bytes_across_every_generation() {
    let mib = 1024 * 1024;
    assert!(pool_allocation_fits(
        256 * mib,
        [128 * mib].into_iter(),
        128 * mib,
        MAX_MUTATOR_POOL_RETAINED_BYTES
    ));
    assert!(!pool_allocation_fits(
        256 * mib,
        [128 * mib].into_iter(),
        128 * mib + 1,
        MAX_MUTATOR_POOL_RETAINED_BYTES
    ));
    assert!(!pool_allocation_fits(
        usize::MAX,
        [usize::MAX].into_iter(),
        1,
        usize::MAX
    ));
}

#[test]
fn render_buffer_queue_absorbs_one_queued_compositor_frame() {
    assert!(mutator_buffer_slot_available(2, false));
    assert!(!mutator_buffer_slot_available(3, false));
    assert!(mutator_buffer_slot_available(3, true));
}

#[test]
fn zero_sized_mutator_configure_still_has_one_safe_pixel() {
    let layout = mutator_frame_layout(0, 0, 1.0).unwrap();
    assert_eq!((layout.device_width, layout.device_height), (1, 1));
    assert_eq!(layout.bytes, 4);
}

#[test]
fn mutator_frame_layout_rejects_invalid_scales() {
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            mutator_frame_layout(INITIAL_WIDTH, INITIAL_HEIGHT, scale).is_err(),
            "scale {scale} must not reach allocation"
        );
    }
}

#[test]
fn mutator_frame_layout_accepts_its_exact_memory_boundary() {
    let layout = mutator_frame_layout(4096, 4096, 1.0).unwrap();
    assert_eq!(layout.bytes, MAX_MUTATOR_FRAME_BYTES);
}

#[test]
fn mutator_frame_layout_rejects_one_pixel_beyond_its_memory_boundary() {
    let error = mutator_frame_layout(4096, 4097, 1.0).unwrap_err();
    assert!(error.to_string().contains("framebuffer needs"), "{error:#}");
}

#[test]
fn mutator_frame_layout_rejects_an_oversized_axis_before_allocation() {
    let error = mutator_frame_layout(MAX_MUTATOR_DEVICE_EXTENT + 1, 1, 1.0).unwrap_err();
    assert!(error.to_string().contains("render limit"), "{error:#}");
}

#[test]
fn mutator_frame_layout_rejects_huge_protocol_dimensions_without_overflow() {
    for dimensions in [(u32::MAX, 1), (1, u32::MAX), (u32::MAX, u32::MAX)] {
        assert!(
            mutator_frame_layout(dimensions.0, dimensions.1, f32::MAX).is_err(),
            "{dimensions:?} must be rejected rather than wrapped"
        );
    }
}

#[test]
fn mutator_frame_layout_rejects_logical_extents_wayland_cannot_express() {
    let error = mutator_frame_layout(u32::MAX, 1, f32::MIN_POSITIVE).unwrap_err();
    assert!(error.to_string().contains("logical width"), "{error:#}");
}

/// Planning a chat records the exact future checkout without creating
/// either Git resource. This is the storage boundary which lets a large
/// catalog of unsent chats remain only a catalog of small records.
#[test]
fn a_deferred_chat_plan_creates_neither_branch_nor_worktree() {
    let (_temporary, repository) = test_repository();
    let identity = uuid::Uuid::new_v4().simple().to_string();
    let expected_branch = format!("mutator/{identity}/chat-31");
    let expected_path = select_worktree_storage_directory(&repository)
        .unwrap()
        .join(format!("chat-31-{identity}"));

    let workspace = ChatWorkspace::plan_with_identity(&repository, 31, &identity).unwrap();

    assert_eq!(workspace.identity, identity);
    assert_eq!(workspace.branch, expected_branch);
    assert_eq!(workspace.path, expected_path);
    assert!(!workspace.path.exists());
    assert!(!checkout_git_status(
        &repository,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", workspace.branch),
        ],
        "verify deferred test branch is absent",
    )
    .unwrap());
    assert_eq!(workspace.base_branch, "main");
    assert_eq!(workspace.base_oid, head_of(&repository));
}

#[test]
fn both_sidebar_buttons_carry_the_space_warning_clear_of_their_labels() {
    let font = test_font();
    let height = new_app_top() + new_app_height();
    // The divider moves the buttons' width under the sign, so the sign
    // has to stand clear of the label at every width a divider can leave.
    for sidebar in [MIN_SIDEBAR_WIDTH, DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH] {
        let width = sidebar;
        for (button, label, label_size) in [
            (new_chat_button_area(sidebar), "(+) New Chat", 16.0_f32),
            (new_app_button_area(sidebar), "(+) New App", 15.0),
        ] {
            // The label is drawn into the room the sign's column leaves,
            // so what it must stand clear of is that fitted label rather
            // than the whole one.
            let fitted = fit_text_prefix(
                &font,
                label,
                button.width - SIDEBAR_BUTTON_LABEL_INSET - workspace_space_sign_column(&font),
                label_size,
            );
            let label_right = button.x
                + SIDEBAR_BUTTON_LABEL_INSET
                + text_width(&font, &fitted, label_size).ceil() as i32;
            assert!(
                !fitted.is_empty(),
                "at sidebar {sidebar} the sign's column left the {label} button no label"
            );
            for warning in [WorkspaceSpaceWarning::Low, WorkspaceSpaceWarning::Critical] {
                let mut pixels = vec![0u8; (width * height * 4) as usize];
                let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
                render_workspace_space_sign(&mut canvas, &font, button, warning);
                let color = warning.color();
                let marked = (0..height)
                    .flat_map(|y| (0..width).map(move |x| (x, y)))
                    .filter(|(x, y)| {
                        let index = ((y * width + x) * 4) as usize;
                        pixels[index..index + 3].iter().any(|channel| *channel > 0)
                    })
                    .collect::<Vec<_>>();
                assert!(
                    !marked.is_empty(),
                    "the {label} button drew no sign at sidebar {sidebar}"
                );

                // The mark is the warning's own color where it covers a
                // pixel completely, which is what makes yellow and red
                // tell the two readings apart at a glance.
                assert!(
                    marked.iter().any(|(x, y)| {
                        let index = ((y * width + x) * 4) as usize;
                        pixels[index..index + 3] == [color.2, color.1, color.0]
                    }),
                    "the {label} button's sign is not drawn in its own color"
                );

                let left = marked.iter().map(|(x, _)| *x).min().unwrap();
                let right = marked.iter().map(|(x, _)| *x).max().unwrap();
                let top = marked.iter().map(|(_, y)| *y).min().unwrap();
                let bottom = marked.iter().map(|(_, y)| *y).max().unwrap();
                assert!(
                    left > label_right,
                    "at sidebar {sidebar} the {label} button's sign at {left} runs into                          its label ending at {label_right}"
                );
                assert!(
                    right < button.x + button.width && left >= button.x,
                    "at sidebar {sidebar} the {label} button's sign leaves the button                          sideways"
                );
                assert!(
                    top >= button.y && bottom < button.y + button.height,
                    "the {label} button's sign leaves the button vertically"
                );
                // Centred on the button's own middle row, so the two
                // buttons — different heights, differently sized labels —
                // carry the sign on the line their labels sit on.
                let center = button.y + button.height / 2;
                assert!(
                    ((top + bottom) / 2 - center).abs() <= 1,
                    "the {label} button's sign is not centred in it"
                );
            }
        }
    }
}

#[test]
fn rewritten_commondir_cannot_redirect_build_coordination() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 81).unwrap();
    let alternate_common = workspace.path.join("alternate-common");
    fs::create_dir(&alternate_common).unwrap();
    fs::create_dir(alternate_common.join("objects")).unwrap();
    seeddesk_atomic_file::write(
        workspace.private_git_directory.join("commondir"),
        format!("{}\n", alternate_common.display()),
    )
    .unwrap();
    let alternate_lock = alternate_common.join("seeddesk/vm-acceptance.lock");

    let inspect_error = workspace.inspect().unwrap_err();
    assert!(format!("{inspect_error:#}").contains("Mutator Git topology changed"));
    let sandbox_error = workspace.sandboxed_build_command(81).unwrap_err();
    assert!(format!("{sandbox_error:#}").contains("Mutator Git topology changed"));
    assert!(!alternate_lock.exists());
}

#[test]
fn proposal_chat_identity_is_unique_across_mutator_process_counters() {
    let (_temporary, repository) = test_repository();
    // Two Mutator windows may both call their first chat `1`; the branch
    // UUID, not that process-local counter, is the durable manager key.
    let first = ChatWorkspace::create(&repository, 1).unwrap();
    let second = ChatWorkspace::create(&repository, 1).unwrap();
    assert_ne!(proposal_chat_id(&first), proposal_chat_id(&second));
    assert!(proposal_chat_id(&first).starts_with("mutator/"));
    assert!(proposal_chat_id(&first).ends_with("/chat-1"));
}

/// Preview rules live in `repository_apps::classify_preview`; this verifies Mutator queries it with
/// the chat's own worktree and changed paths so offered previews match what the gate hands over.
#[test]
fn a_registry_preview_comes_from_the_chats_own_changed_paths() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 75).unwrap();
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );

    for path in [
        "apps/second-app/src/main.rs",
        "apps/first-app/seeddesk-app.toml",
        "apps/second-app/Cargo.lock",
    ] {
        let changed = workspace.path.join(path);
        fs::create_dir_all(changed.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&changed, "// app change\n").unwrap();
    }
    run_git(&workspace.path, &["add", "apps"]);
    run_git(&workspace.path, &["commit", "-q", "-m", "change two apps"]);
    let preview = chat_preview_scope(&workspace).unwrap();
    assert_eq!(
        preview,
        PreviewScope::registry(["first-app".to_owned(), "second-app".to_owned()]).unwrap()
    );
    assert_eq!(preview.hand_over(), "apps first-app second-app");

    seeddesk_atomic_file::write(workspace.path.join("Cargo.lock"), "# root change\n").unwrap();
    run_git(&workspace.path, &["add", "Cargo.lock"]);
    run_git(&workspace.path, &["commit", "-q", "-m", "change the root"]);
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
}

#[test]
fn every_prepare_assignment_is_reachable_without_changing_its_approval() {
    let font = test_font();
    let additional = (2..=16)
        .map(|index| PreparedChatLaunch {
            agent: ChatAgent::chosen(AgentModel::CodexSol),
            fleet: PreparedFleet::default(),
            opening: format!("Opening {index} exact assigned work {}", "word ".repeat(80)),
        })
        .collect::<Vec<_>>();
    let consent = prepared_chat_consent_projection_for_launches(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        PreparedFleet::default(),
        "First exact assignment",
        &additional,
        2000,
    );
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let _restore = RestoreAppearance::with_text_size(size);
        let first = prepared_chat_consent_body(&font, 280, 640, 480, &consent, true, 0);
        let all = consent_lines_text(&first.lines);
        for index in 1..=16 {
            assert!(
                all.contains(&format!("Opening {index} ·")),
                "missing assignment {index}: {all}"
            );
        }
        assert!(all.contains("past its preview"));
        assert!(first.scrollbar.thumb().is_some());
        let last = prepared_chat_consent_body(&font, 280, 640, 480, &consent, true, i32::MAX);
        assert_eq!(
            last.scrollbar.offset,
            last.scrollbar.total - last.scrollbar.visible
        );
        assert_eq!(first.viewport, last.viewport);
        assert_eq!(consent.launch_count(), 16);
        assert_eq!(prepared_chat_consent_key_target(Keysym::Return), None);
    }
}

#[test]
fn prepare_summary_preserves_single_fleets_and_marks_paused_multi_openings() {
    let font = test_font();
    let mut single = prepared_chat_consent_projection(
        "single".to_owned(),
        ChatAgent::chosen(AgentModel::CodexSol),
        "One opening",
        2000,
    );
    let shown = |card: &PreparedChatConsentWire| {
        prepared_chat_consent_body(&font, 230, 1280, 800, card, true, 0).lines
    };
    let lines = shown(&single);
    let text = consent_lines_text(&lines);
    assert!(text.contains(&format!(
        "{} · opening: {} characters, {} lines",
        single.fleet.summary(single.agent),
        single.opening_chars,
        single.opening_lines
    )));
    assert!(!text.contains("1 openings") && !text.contains("1 chats"));
    single
        .additional_launches
        .push(PreparedChatLaunchConsentWire {
            agent: ChatAgent::Mixed,
            fleet: PreparedFleet {
                own: 2,
                also: Vec::new(),
            },
            opening_preview: "Second preview".to_owned(),
            opening_chars: 5000,
            opening_lines: 70,
            opening_beyond_preview: 4900,
        });
    single.requester_paused = true;
    let lines = shown(&single);
    let text = consent_lines_text(&lines);
    assert!(text.contains("2 openings · 3 chats"));
    assert!(text.contains("Each numbered opening below names its model/count fleet."));
    assert!(text.contains("every chat of this opening is prepared from all 5000 characters"));
    assert!(lines
        .iter()
        .any(|line| line.0.starts_with("The requester is paused")
            && line.3 == pending_confirmation_color()));
}

#[test]
fn two_prepare_openings_are_reached_by_scroll_and_approved_once_as_frozen() {
    seeddesk_test_seal::seal_test!();
    for (width, height, size) in [
        (1280, 800, seeddesk_ui::appearance::TextSize::default()),
        (640, 480, seeddesk_ui::appearance::TextSize::LARGEST),
    ] {
        let _restore = RestoreAppearance::with_text_size(size);
        let (mut window, index) =
            HeadlessMutator::open_live_chat("00000000000000000000000000000403");
        window.resize(width, height);
        let first = (0..30)
            .map(|line| format!("First opening line {line:02}\n"))
            .collect::<String>();
        let extra = PreparedChatLaunch {
            agent: ChatAgent::Mixed,
            fleet: PreparedFleet::default(),
            opening: "Second opening".to_owned(),
        };
        let consent = prepared_chat_consent_projection_for_launches(
            "two-openings".to_owned(),
            ChatAgent::chosen(AgentModel::CodexSol),
            PreparedFleet::default(),
            &first,
            &[extra],
            2000,
        );
        window.mutator.chats[index].shared.pending_prepared_chat = Some(consent.clone());
        window.draw();
        assert!(window.mutator.active_prepared_chat_consent_is_presented());
        let bar = window.mutator.scrollbar(ScrollBand::PreparedChat).unwrap();
        let maximum = (bar.total - bar.visible).max(0);
        assert!(maximum > 0);
        let point = (f64::from(bar.x - 20), f64::from(bar.track_top + 20));
        let notches = maximum / i64::from(seeddesk_ui::appearance::metric(36)) + 2;
        assert!(notches <= 128);
        window.wheel(point, notches as i32);
        let reached_second = |window: &HeadlessMutator| {
            let bar = window.mutator.scrollbar(ScrollBand::PreparedChat).unwrap();
            let body = prepared_chat_consent_body(
                &window.mutator.font,
                window.mutator.sidebar_width,
                width,
                height,
                &consent,
                true,
                bar.offset as i32,
            );
            assert!(body
                .lines
                .iter()
                .any(|(text, baseline, _, _)| text.starts_with("Opening 2")
                    && *baseline - bar.offset as i32 >= 0
                    && *baseline - bar.offset as i32 <= body.viewport.height));
            assert_eq!(bar.offset, maximum);
        };
        reached_second(&window);
        window.press_key(Keysym::Home, None);
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::PreparedChat)
                .unwrap()
                .offset,
            0
        );
        let bar = window.mutator.scrollbar(ScrollBand::PreparedChat).unwrap();
        let (top, height_thumb) = bar.thumb().unwrap();
        let start = (
            f64::from(bar.x + scrollbar_width() / 2),
            f64::from(bar.track_top + top + height_thumb / 2),
        );
        let end = (start.0, f64::from(bar.track_top + bar.track_height));
        window.sweep(start, end);
        reached_second(&window);
        window.press_key(Keysym::Home, None);
        window.press_key(Keysym::Page_Down, None);
        assert!(
            window
                .mutator
                .scrollbar(ScrollBand::PreparedChat)
                .unwrap()
                .offset
                > 0
        );
        window.press_key(Keysym::End, None);
        reached_second(&window);
        window.press_key(Keysym::Return, None);
        assert!(
            window.mutator.active_pending_prepared_chat().is_some(),
            "reflex Enter approves nothing"
        );
        while let Some(request) = window.host_request() {
            assert!(!matches!(
                request.command,
                ChatHostWireCommand::PreparedChatDecision { .. }
            ));
        }
        let mut replacement = consent.clone();
        replacement.request_id = "replacement-openings".to_owned();
        window.mutator.chats[index].shared.pending_prepared_chat = Some(replacement.clone());
        window.draw();
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::PreparedChat)
                .unwrap()
                .offset,
            0
        );
        window.press_key(Keysym::F6, None);
        assert!(window.mutator.ring_controls().len() <= 32);
        walk_ring_to(&mut window, ClickTarget::CreatePreparedChat);
        window.hold_key(Keysym::Return, None);
        window.hold_for(Duration::from_millis(1100), Duration::from_millis(20));
        window.release_key();
        window.settle_filesystem();
        let requests = std::iter::from_fn(|| window.host_request())
            .filter(|request| {
                matches!(
                    request.command,
                    ChatHostWireCommand::PreparedChatDecision { .. }
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 1);
        assert!(
            matches!(&requests[0].command, ChatHostWireCommand::PreparedChatDecision {
            prepared_chat_request_id, decision: PreparedChatDecisionWire::Create { .. }
        } if prepared_chat_request_id == &replacement.request_id)
        );
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_prepared_chat
                .as_ref(),
            Some(&replacement)
        );
    }
}

/// A click on a chat still being prepared opens it once its durable record is
/// adopted, as its notice says; a later choice of another chat replaces that
/// click. Before, the click was simply lost when it landed a moment early.
#[test]
fn a_chat_clicked_while_being_prepared_opens_once_its_record_is_adopted() {
    seeddesk_test_seal::seal_test!();
    const OTHER: &str = "00000000000000000000000000000404";
    const PREPARING: &str = "00000000000000000000000000000405";
    let mut window = HeadlessMutator::open();
    window.store_chat(OTHER);
    window.store_chat(PREPARING);
    // The window arranges its list, so a chat is found by its identity.
    let at =
        |window: &HeadlessMutator, identity: &str| window.mutator.chats.index_of(identity).unwrap();
    let active = |window: &HeadlessMutator| {
        window
            .mutator
            .active_chat
            .map(|index| window.mutator.chats[index].identity().to_owned())
    };
    let set_preparing = |window: &mut HeadlessMutator, preparing: bool| {
        let index = at(window, PREPARING);
        window.mutator.chats[index].shared.liveness = if preparing {
            SharedLiveness::PreparedChatPending {
                source_chat: OTHER.to_owned(),
                request_id: "still preparing".to_owned(),
            }
        } else {
            SharedLiveness::Dormant
        };
    };
    window.mutator.select_chat(at(&window, OTHER));

    set_preparing(&mut window, true);
    window.mutator.select_chat(at(&window, PREPARING));
    assert_eq!(active(&window).as_deref(), Some(OTHER));
    assert!(window.mutator.notice.is_some());
    assert_eq!(
        window
            .mutator
            .requested_chat_selection
            .as_ref()
            .map(|(chat, _)| chat.as_str()),
        Some(PREPARING),
        "the click is remembered"
    );
    set_preparing(&mut window, false);
    window.mutator.open_requested_chat();
    assert_eq!(active(&window).as_deref(), Some(PREPARING));

    window.mutator.select_chat(at(&window, OTHER));
    set_preparing(&mut window, true);
    window.mutator.select_chat(at(&window, PREPARING));
    window.mutator.select_chat(at(&window, OTHER));
    set_preparing(&mut window, false);
    window.mutator.open_requested_chat();
    assert_eq!(
        active(&window).as_deref(),
        Some(OTHER),
        "the person's later choice stands"
    );
}
