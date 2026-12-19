//! Compare the actual conversation view, not just isolated GPU primitives.
use super::*;
use crate::frontend::manager_operations::ManagerAction;
use crate::frontend::tests::render_performance::{synthetic_chats, synthetic_mutator_view};

#[test]
fn gpu_conversation_matches_software_at_fractional_scale_and_after_scroll() {
    let mut gpu = crate::gpu::tests::oracle();
    let (_temporary, store) = test_chat_store();
    let chats = synthetic_chats(&store, 12);
    let font = test_font();
    let settings = SettingsPanel::default();
    let manager = MergeManagerModel::default();
    let merges = BTreeSet::new();
    for scale in [1.0, 1.25, 2.0] {
        let layout = mutator_frame_layout(900, 640, scale).unwrap();
        let mut view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
        for first in [0, 4] {
            view.sidebar_first_visible = first;
            let mut software = vec![0; layout.bytes];
            render_mutator(
                &mut Canvas::over(&mut software, layout.width, layout.height, scale),
                900,
                640,
                &font,
                &view,
            );
            let mut scene = crate::ui::paint::gpu_scene::Scene::default();
            render_mutator(
                &mut Canvas::gpu(layout.width, layout.height, scale, &mut scene),
                900,
                640,
                &font,
                &view,
            );
            assert!(!scene.overflowed);
            let commands = gpu
                .render(&scene, layout.width as u32, layout.height as u32, None)
                .unwrap();
            gpu.queue.submit([commands]);
            let pixels = gpu.read_pixels().unwrap();
            for (index, (gpu, cpu)) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(software.as_chunks::<4>().0)
                .enumerate()
            {
                assert!(
                    gpu.iter()
                        .zip([cpu[2], cpu[1], cpu[0], cpu[3]])
                        .all(|(a, b)| a.abs_diff(b) <= 4),
                    "scale {scale}, sidebar {first}, pixel ({},{}): GPU {gpu:?} CPU {cpu:?}",
                    index % layout.width as usize,
                    index / layout.width as usize
                );
            }
        }
    }
}

#[test]
fn returning_to_software_invalidates_old_pixels_and_keeps_the_live_window() {
    seeddesk_test_seal::seal_test!();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    headless.mutator.draw().unwrap();
    assert!(!headless.mutator.buffers.is_empty());
    let surface = headless.mutator.window.wl_surface().clone();
    let size = (headless.mutator.width, headless.mutator.height);
    let retired = headless.mutator.pending_frame_receipt.unwrap();
    assert!(headless.mutator.frames.callback_pending());
    headless.mutator.return_to_software();
    assert!(headless.mutator.frames.should_draw(true));
    for buffer in &headless.mutator.buffers {
        assert_eq!(
            buffer.unpainted,
            Damage::whole(DeviceRect::new(0, 0, buffer.width, buffer.height))
        );
    }
    headless.mutator.draw().unwrap();
    assert_eq!(headless.mutator.window.wl_surface(), &surface);
    assert_eq!((headless.mutator.width, headless.mutator.height), size);
    assert!(headless.mutator.gpu.is_none());
    let replacement = headless.mutator.pending_frame_receipt.unwrap();
    assert_ne!(retired, replacement);
    let consent = DiagnosticConsentIdentity {
        chat_identity: "recovery-chat".to_owned(),
        request_id: "gpu-recovery-fixture".to_owned(),
        digest: "replacement-card".to_owned(),
    };
    headless.mutator.submitted_diagnostic_consent = Some(consent.clone());
    headless.mutator.complete_frame_receipt(retired);
    assert!(headless.mutator.frames.callback_pending());
    assert!(headless.mutator.presented_diagnostic_consent.is_none());
    headless.mutator.complete_frame_receipt(replacement);
    assert!(!headless.mutator.frames.callback_pending());
    assert_eq!(headless.mutator.presented_diagnostic_consent, Some(consent));
}

/// CPU work to prepare the same high-resolution view as mutator.redraw.
/// Excludes driver submission, GPU execution and display presentation.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_gpu_scene() {
    let (_directory, store) = test_chat_store();
    let font = test_font();
    let count = 8 * crate::performance::support::scale();
    let chats = synthetic_chats(&store, count);
    let manager = MergeManagerModel::default();
    let settings = SettingsPanel::default();
    let merges = BTreeSet::new();
    let (width, height, scale) = (1920, 1046, 2.0);
    let layout = mutator_frame_layout(width, height, scale).unwrap();
    let view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    crate::performance::support::measure(
        || {
            let mut scene = crate::ui::paint::gpu_scene::Scene::default();
            render_mutator(
                &mut Canvas::gpu(layout.width, layout.height, scale, &mut scene),
                width,
                height,
                &font,
                &view,
            );
            assert!(!scene.overflowed);
            assert!(!scene.commands.is_empty());
            std::hint::black_box(&scene);
            layout.bytes as u64
        },
        count,
    );
}

#[test]
fn gpu_wayland_window_presents_resizes_and_recovers_from_device_loss() {
    seeddesk_test_seal::seal_test!();
    // Software Vulkan is intentional here (prod uses CPU without HW); _oracle serializes
    // process-wide Vulkan across the renderer's lifetime.
    let _oracle = crate::gpu::tests::oracle();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    let renderer = crate::gpu::test_connect_renderer(
        &headless.connection,
        headless.mutator.window.wl_surface(),
    )
    .expect("Vulkan Wayland renderer");
    headless.mutator.gpu.put(renderer);
    headless.mutator.chats = synthetic_chats(&headless.mutator.chat_store, 2).into();
    headless.mutator.active_chat = Some(0);
    headless.mutator.chats[0]
        .chat
        .input
        .insert_str("Keep this unsent draft.");
    let transcript = headless.mutator.chats[0].chat.messages[0].text.clone();
    for (width, height, scale) in [(800, 600, 1.0), (960, 720, 1.25), (640, 480, 2.0)] {
        headless.resize(width, height);
        headless.mutator.scale = scale;
        headless.mutator.frames.invalidate();
        headless.draw();
        assert!(
            headless.mutator.gpu.is_some(),
            "GPU frame must not silently fall back"
        );
        assert!(
            !headless.mutator.frames.callback_pending(),
            "display callback completed"
        );
    }
    let surface = headless.mutator.window.wl_surface().clone();
    headless.mutator.gpu.as_ref().unwrap().test_lose_device();
    headless.mutator.check_graphics_device();
    assert!(headless.mutator.gpu.is_none());
    assert!(headless.mutator.frames.should_draw(true));
    headless.draw();
    assert_eq!(headless.mutator.window.wl_surface(), &surface);
    assert!(!headless.mutator.frames.callback_pending());
    assert!(!headless.mutator.buffers.is_empty());
    assert_eq!(headless.mutator.active_chat, Some(0));
    assert_eq!(
        headless.mutator.chats[0].chat.input.text(),
        "Keep this unsent draft."
    );
    assert_eq!(headless.mutator.chats[0].chat.messages[0].text, transcript);
}

#[test]
fn gpu_shared_memory_bridge_keeps_rendering_and_window_state() {
    seeddesk_test_seal::seal_test!();
    // Held to the end: the process's Vulkan turn covers the window's renderer.
    let _oracle = crate::gpu::tests::oracle();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    let mut renderer = crate::gpu::test_connect_renderer(
        &headless.connection,
        headless.mutator.window.wl_surface(),
    )
    .expect("available Vulkan adapter");
    renderer.use_shared_memory();
    headless.mutator.gpu.put(renderer);
    let surface = headless.mutator.window.wl_surface().clone();
    for (width, height) in [(320, 240), (480, 300)] {
        headless.resize(width, height);
        headless.draw();
        assert!(headless.mutator.pending_gpu_frame.is_some());
        // Waiting is confined to this physical-GPU oracle test. Production
        // advances the same completion once per ordinary UI turn.
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(60));
        while headless.mutator.pending_gpu_frame.is_some() {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "GPU bridge oracle never completed"
            );
            headless.draw();
        }
        assert!(headless.mutator.gpu.as_ref().unwrap().needs_shared_memory());
        assert!(!headless.mutator.buffers.is_empty());
        assert_eq!(headless.mutator.window.wl_surface(), &surface);
        assert!(!headless.mutator.frames.callback_pending());
    }
}

#[test]
fn pending_gpu_frames_do_not_change_the_shown_manager_press_authority() {
    seeddesk_test_seal::seal_test!();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    let snapshot = |attempt| {
        Arc::new(test_manager_snapshot(ManagerPhase::Validating {
            oid: "a".repeat(40),
            attempt,
            started_unix_ms: 0,
            output_path: PathBuf::from("/fixture/gate.log"),
            failures_since_merge: 0,
        }))
    };
    headless.mutator.manager_open = true;
    headless.mutator.merge_manager_model.snapshot = Some(snapshot(1));
    headless.draw();
    let original = headless
        .mutator
        .drawn_manager_action(ClickTarget::StopManagerValidation);
    assert_eq!(
        original,
        Some(ManagerAction::Stop {
            oid: "a".repeat(40),
            attempt: 1
        })
    );
    let source = crate::gpu::test_readback::Source::default();
    headless.mutator.injected_gpu_readback = Some(source.clone());
    headless.mutator.merge_manager_model.snapshot = Some(snapshot(2));
    headless.mutator.frames.invalidate();
    headless.draw();
    assert!(headless.mutator.pending_gpu_frame.is_some());
    assert_eq!(
        headless
            .mutator
            .drawn_manager_action(ClickTarget::StopManagerValidation),
        original
    );
    headless.mutator.merge_manager_model.snapshot = Some(snapshot(3));
    headless.mutator.frames.invalidate();
    source.ready([0, 0, 0, 255]);
    headless.mutator.check_graphics_device();
    assert!(headless.mutator.pending_gpu_frame.is_none());
    assert_eq!(
        headless
            .mutator
            .drawn_manager_action(ClickTarget::StopManagerValidation),
        original
    );
    headless.draw();
    assert_eq!(
        headless
            .mutator
            .drawn_manager_action(ClickTarget::StopManagerValidation),
        Some(ManagerAction::Stop {
            oid: "a".repeat(40),
            attempt: 3
        })
    );
}

#[test]
fn gpu_recovery_and_close_retire_without_waiting_and_close_stays_on_software() {
    seeddesk_test_seal::seal_test!();
    for cause in ["map-error", "deadline", "close"] {
        let mut headless = crate::frontend::headless::HeadlessMutator::open();
        let source = crate::gpu::test_readback::Source::default();
        let (retirement, mut probe) = crate::gpu::test_readback::retirement();
        headless.mutator.injected_gpu_readback = Some(source.clone());
        headless.mutator.injected_gpu_retirement = Some(retirement);
        headless.draw();
        assert_eq!(source.begins(), 1);
        match cause {
            "map-error" => {
                source.fail();
                headless.mutator.check_graphics_device();
            }
            "deadline" => {
                headless.clock().advance(Duration::from_secs(61));
                headless.mutator.check_graphics_device();
            }
            "close" => headless.mutator.close_window(),
            _ => unreachable!(),
        }
        assert!(headless.mutator.pending_gpu_frame.is_none());
        assert!(headless.mutator.injected_gpu_readback.is_none());
        assert!(headless.mutator.retired_gpu.is_some());
        headless.mutator.check_graphics_device();
        assert!(!headless
            .mutator
            .retired_gpu
            .as_ref()
            .unwrap()
            .is_disposing());
        assert_eq!(probe.drops(), 0);
        headless.mutator.frames.invalidate();
        headless.draw();
        assert_eq!(
            source.begins(),
            1,
            "closing or recovery cannot start another readback"
        );
        assert!(!headless.mutator.buffers.is_empty());
        if cause == "close" {
            drop(headless);
            assert_eq!(
                probe.drops(),
                0,
                "an outstanding queue is leaked at exit rather than joined"
            );
            continue;
        }
        probe.empty_queue();
        headless.mutator.check_graphics_device();
        assert!(headless
            .mutator
            .retired_gpu
            .as_ref()
            .unwrap()
            .is_disposing());
        headless.run_until(
            "the native disposal worker to reach its injected barrier",
            |_| probe.started(),
        );
        headless.mutator.frames.invalidate();
        headless.draw();
        assert_eq!(
            probe.drops(),
            0,
            "software still draws while native disposal is blocked"
        );
        probe.release();
        headless.run_until(
            "the retired renderer to finish off the window thread",
            |headless| {
                headless.mutator.check_graphics_device();
                headless.mutator.retired_gpu.is_none()
            },
        );
        assert_eq!(probe.drops(), 1);
    }
}

#[test]
fn a_lost_gpu_is_retired_in_one_turn_and_never_polled_again() {
    seeddesk_test_seal::seal_test!();
    for loss in ["known", "poll-error"] {
        let mut headless = crate::frontend::headless::HeadlessMutator::open();
        let source = crate::gpu::test_readback::Source::default();
        let (retirement, probe) = crate::gpu::test_readback::retirement();
        headless.mutator.injected_gpu_readback = Some(source.clone());
        headless.mutator.injected_gpu_retirement = Some(retirement);
        headless.draw();
        match loss {
            "known" => probe.lose_device(),
            "poll-error" => probe.fail_poll(),
            _ => unreachable!(),
        }
        source.fail();
        headless.mutator.check_graphics_device();
        assert!(headless.mutator.pending_gpu_frame.is_none());
        assert!(headless.mutator.injected_gpu_readback.is_none());
        assert!(headless.mutator.retired_gpu.is_none());
        assert_eq!(
            probe.drops(),
            1,
            "{loss} must finish retirement in this turn"
        );
        let polls = probe.polls();
        assert_eq!(polls, usize::from(loss == "poll-error"));
        for _ in 0..3 {
            headless.mutator.check_graphics_device();
            headless.mutator.frames.invalidate();
            headless.draw();
        }
        assert_eq!(
            probe.polls(),
            polls,
            "retired devices receive no more polls"
        );
        assert_eq!(probe.drops(), 1);
        assert_eq!(source.begins(), 1, "software frames start no new readback");
    }
}

#[test]
fn pending_readback_does_not_submit_and_new_input_uses_software() {
    seeddesk_test_seal::seal_test!();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    headless.mutator.chats = synthetic_chats(&headless.mutator.chat_store, 2).into();
    headless.mutator.active_chat = Some(0);
    headless.focus();
    let source = crate::gpu::test_readback::Source::default();
    headless.mutator.injected_gpu_readback = Some(source.clone());
    headless.draw();
    assert_eq!(source.begins(), 1);
    assert!(headless.mutator.pending_gpu_frame.is_some());
    assert!(headless.mutator.buffers.is_empty());
    assert!(headless.mutator.pending_frame_receipt.is_none());
    assert!(!headless.mutator.frames.callback_pending());
    for _ in 0..5 {
        headless.draw();
    }
    assert_eq!(
        source.begins(),
        1,
        "one scene and one readback per unchanged revision"
    );
    headless.type_text("new input while mapping");
    assert!(headless.mutator.chats[0]
        .chat
        .input
        .text()
        .contains("new input while mapping"));
    headless.draw();
    assert_eq!(source.begins(), 1);
    assert!(!headless.mutator.buffers.is_empty());
    let software = headless.window_frame();
    let receipt = headless.mutator.pending_frame_receipt;
    source.ready([7, 11, 13, 255]);
    headless.draw();
    assert!(headless.mutator.pending_gpu_frame.is_none());
    assert_eq!(
        headless.mutator.pending_frame_receipt, receipt,
        "superseded pixels attach no receipt"
    );
    assert_eq!(headless.window_frame().differing_pixels(&software, None), 0);
    // A later genuine invalidation can use the renderer again.
    headless.mutator.frames.invalidate();
    headless.draw();
    assert_eq!(source.begins(), 2);
    headless.mutator.close_window();
    assert!(headless.mutator.pending_gpu_frame.is_none());
    source.ready([0, 0, 0, 255]);
    assert!(headless.mutator.exit || headless.mutator.workers.filesystem.close_requested);
}

#[test]
fn pending_gpu_pixels_are_fenced_to_geometry_actions_and_frontend_incarnation() {
    seeddesk_test_seal::seal_test!();
    for supersession in ["resize", "scale", "incarnation", "sign-off", "recovery"] {
        let mut headless = crate::frontend::headless::HeadlessMutator::open();
        let source = crate::gpu::test_readback::Source::default();
        headless.mutator.injected_gpu_readback = Some(source.clone());
        headless.draw();
        let submitted = headless.mutator.pending_frame_receipt;
        match supersession {
            "resize" => headless.resize(480, 300),
            "scale" => headless.mutator.scale = 1.25,
            "incarnation" => headless.mutator.gpu_frame_incarnation = "replacement".to_owned(),
            "sign-off" => {
                headless.mutator.submitted_flake_sign_off = Some("newer receipt".to_owned())
            }
            "recovery" => headless.mutator.return_to_software(),
            _ => unreachable!(),
        }
        if supersession == "sign-off" {
            headless.mutator.frames.invalidate();
        }
        source.ready([7, 11, 13, 255]);
        headless.mutator.check_graphics_device();
        assert!(
            headless.mutator.pending_gpu_frame.is_none(),
            "{supersession}"
        );
        assert_eq!(headless.mutator.pending_frame_receipt, submitted);
        assert!(headless.mutator.presented_flake_sign_off.is_none());
    }
}

#[test]
fn map_failure_disconnect_and_elapsed_deadline_recover_without_a_wait() {
    seeddesk_test_seal::seal_test!();
    for error in ["map", "disconnect", "deadline"] {
        let mut headless = crate::frontend::headless::HeadlessMutator::open();
        let source = crate::gpu::test_readback::Source::default();
        headless.mutator.injected_gpu_readback = Some(source.clone());
        headless.draw();
        match error {
            "map" => source.fail(),
            "disconnect" => source.disconnect(),
            "deadline" => headless.advance(Duration::from_secs(60)),
            _ => unreachable!(),
        }
        headless.mutator.check_graphics_device();
        assert!(headless.mutator.pending_gpu_frame.is_none());
        assert!(headless.mutator.injected_gpu_readback.is_none());
        assert!(headless.mutator.pending_frame_receipt.is_none());
        headless.draw();
        assert!(!headless.mutator.buffers.is_empty());
        assert_eq!(
            source.begins(),
            1,
            "permanent software recovery reports the error once"
        );
    }
}

#[test]
fn a_ready_gpu_frame_waits_for_existing_slots_without_another_request() {
    seeddesk_test_seal::seal_test!();
    let mut headless = crate::frontend::headless::HeadlessMutator::open();
    headless.draw();
    // First frame is still attached; withhold round trips so all buffer slots stay active.
    for _ in 1..MAX_MUTATOR_FRAME_BUFFERS {
        headless.mutator.frames.invalidate();
        headless.mutator.draw().unwrap();
        let receipt = headless.mutator.pending_frame_receipt.unwrap();
        headless.mutator.complete_frame_receipt(receipt);
    }
    assert_eq!(headless.mutator.buffers.len(), MAX_MUTATOR_FRAME_BUFFERS);
    let source = crate::gpu::test_readback::Source::default();
    headless.mutator.injected_gpu_readback = Some(source.clone());
    headless.mutator.frames.invalidate();
    headless.mutator.draw().unwrap();
    source.ready([7, 11, 13, 255]);
    headless.mutator.check_graphics_device();
    let revision = headless.mutator.frames.revision();
    for _ in 0..5 {
        headless.mutator.draw().unwrap();
    }
    assert_eq!(source.begins(), 1);
    assert_eq!(headless.mutator.frames.revision(), revision);
    assert!(headless.mutator.pending_gpu_frame.is_some());
    assert_eq!(headless.mutator.buffers.len(), MAX_MUTATOR_FRAME_BUFFERS);
    headless.settle();
    headless.draw();
    assert!(headless.mutator.pending_gpu_frame.is_none());
    assert_eq!(headless.window_frame().pixel(0, 0), (Color(13, 11, 7), 255));
    assert_eq!(
        headless
            .window_frame()
            .pixel(headless.mutator.width - 1, headless.mutator.height - 1),
        (Color(13, 11, 7), 255)
    );
    assert!(headless.mutator.plan.draws().is_empty());
    assert!(headless.mutator.plan.geometry().is_none());
}
