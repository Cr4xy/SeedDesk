//! Verifies the window notifies the desktop over its real socket in the frame's own commit when a
//! host card appears so theme overlays disable on that frame; sender-identity enforcement (Mutator
//! and Settings only) is tested in the broker.

use super::headless::window_awaiting_confirmation;
use super::*;
use crate::frontend::headless::{HeadlessMutator, RestoreAppearance};
use seeddesk_ui::appearance::{self, theme, Snapshot};

#[test]
fn an_approval_card_is_declared_with_the_frame_that_shows_it_and_withdrawn_with_the_one_that_hides_it(
) {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000302");
    window.mutator.select_chat(chat);
    // A folded header leaves the card as the only visible decision.
    window.resize(540, 560);
    assert!(window.mutator.header_toggle_area_now().is_some());
    assert!(!window.mutator.shows_host_card());
    assert_eq!(window.host_card_commits(), Vec::<bool>::new());

    window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    window.mutator.frames.invalidate();
    assert!(window.mutator.shows_host_card());
    assert_eq!(window.host_card_commits(), [true]);
    window.mutator.frames.invalidate();
    assert_eq!(
        window.host_card_commits(),
        [true],
        "a frame still showing the card says nothing new"
    );

    window.mutator.chats[chat].shared.pending_diagnostic = None;
    window.mutator.frames.invalidate();
    assert!(!window.mutator.shows_host_card());
    assert_eq!(window.host_card_commits(), [true, false]);
}

#[test]
fn the_open_take_over_panel_is_declared_as_a_card_and_withdrawn_when_it_closes() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000303");
    window.mutator.select_chat(chat);
    window.resize(540, 560);
    window.mutator.chats[chat].shared.window_control = Some(window_awaiting_confirmation(
        "0000000000000000000000000000bbbb",
        9,
        3,
    ));
    window.mutator.frames.invalidate();
    assert!(window.mutator.window_control_panel_is_open());
    assert_eq!(window.host_card_commits().last(), Some(&true));

    window.mutator.chats[chat].shared.window_control = None;
    window.mutator.frames.invalidate();
    assert!(!window.mutator.window_control_panel_is_open());
    assert_eq!(window.host_card_commits().last(), Some(&false));
}

#[test]
fn an_approval_uses_the_built_in_pixels_and_targets_through_live_theme_changes() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::with_default();
    for high_contrast in [false, true] {
        let mut ordinary = Snapshot::default();
        ordinary.preferences.high_contrast = high_contrast;
        appearance::adopt(ordinary.clone());
        let mut window = HeadlessMutator::open();
        let chat = window.store_chat("00000000000000000000000000000304");
        window.mutator.select_chat(chat);
        window.draw();
        let plain = window.window_frame();
        let (w, h) = (window.mutator.width, window.mutator.height);
        let layout = diagnostic_consent_layout(w, h);
        window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
        window.mutator.frames.invalidate();
        window.draw();
        // The receipt enables Share and schedules its enabled face.
        assert!(window.mutator.card_presented());
        window.draw();
        let protected = window.window_frame();
        for name in ["kohaku", "vitrail", "original"] {
            let mut snapshot = ordinary.clone();
            snapshot.preferences.theme = theme::ThemeName::new(name).unwrap();
            if name == "original" {
                // Even a publication claiming the built-in name must not
                // shrink the buttons or recolour the permission card.
                let mut forged = theme::probe::published();
                forged.theme.name = name.to_owned();
                forged
                    .theme
                    .spacing
                    .mutator
                    .overlays
                    .diagnostic_consent_button_height = 4;
                snapshot.theme = Some(Arc::new(forged));
            }
            appearance::adopt(snapshot);
            window.mutator.frames.invalidate();
            window.draw();
            assert_eq!(
                window
                    .window_frame()
                    .differing_pixels(&protected, Some(layout.card)),
                0,
                "{name}"
            );
            let ring = window.mutator.ring_controls();
            for (area, target) in [
                (layout.review, ClickTarget::ReviewDiagnostic),
                (layout.share, ClickTarget::ShareDiagnostic),
                (layout.deny, ClickTarget::DenyDiagnostic),
            ] {
                assert_eq!(
                    window.mutator.click_target(middle(area)),
                    Some(target),
                    "{name}"
                );
                let control = ring
                    .iter()
                    .find(|control| control.target == target)
                    .expect("reachable card control");
                assert_eq!(control.area, area, "{name} {target:?}");
            }
            assert!(!appearance::TrustedSurface::active());
        }
        assert_ne!(diagnostic_consent_layout(w, h).share, layout.share);
        window.mutator.chats[chat].shared.pending_diagnostic = None;
        window.mutator.frames.invalidate();
        window.draw();
        assert!(window.window_frame().differing_pixels(&plain, None) > 0);
        assert_eq!(
            window.host_card_commits(),
            [true, false],
            "closing the card withdraws the host-card mark even while header buttons stay visible"
        );
        window.mutator.select_settings();
        assert_eq!(window.host_card_commits(), [true, false]);
    }
}

#[test]
fn a_header_grant_and_warning_keep_their_pixels_and_targets_in_a_themed_chat() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::with_default();
    for high_contrast in [false, true] {
        let mut original = Snapshot::default();
        original.preferences.high_contrast = high_contrast;
        appearance::adopt(original.clone());
        let mut window = HeadlessMutator::open();
        let chat = window.store_chat("00000000000000000000000000000307");
        window.attach_host(chat);
        window.mutator.select_chat(chat);
        window.resize(1800, 900);
        let shared = &mut window.mutator.chats[chat].shared;
        shared.candidate_action = Some(CandidateAction::Try);
        shared.blocked_try_reason = Some("Large application".into());
        window.mutator.frames.invalidate();
        window.draw();
        assert!(!window.mutator.shows_host_card());
        assert_eq!(
            window.host_card_commits(),
            Vec::<bool>::new(),
            "persistent header controls do not declare a window-wide host card"
        );
        let layout = window.mutator.presented_header();
        let plain = window.window_frame();
        let mut published = theme::probe::published();
        published.theme.spacing.mutator.header.action_width = 5;
        published.theme.spacing.mutator.header.vm_width = 8;
        published.theme.spacing.mutator.header.action_top = 0;
        let mut altered = original.clone();
        altered.preferences.theme = theme::ThemeName::new(&published.theme.name).unwrap();
        altered.theme = Some(Arc::new(published));
        appearance::adopt(altered);
        window.mutator.frames.invalidate();
        window.draw();
        let themed = window.window_frame();
        assert!(themed.differing_pixels(&plain, None) > 0);
        let controls = window.mutator.ring_controls();
        for (area, target) in [
            (layout.vm(), ClickTarget::VmControl),
            (
                layout.action(),
                ClickTarget::Candidate(CandidateAction::Try),
            ),
            (layout.candidate_advisory(), ClickTarget::CandidateAdvisory),
        ] {
            assert_eq!(window.mutator.click_target(middle(area)), Some(target));
            assert_eq!(themed.differing_pixels(&plain, Some(area)), 0, "{target:?}");
            assert!(
                controls
                    .iter()
                    .any(|item| item.target == target && item.area == area),
                "{target:?}"
            );
        }
        assert!(!appearance::TrustedSurface::active());
        window.resize(540, 560);
        assert_eq!(window.host_card_commits(), Vec::<bool>::new());
        window.mutator.toggle_header_panel();
        assert_eq!(window.host_card_commits(), Vec::<bool>::new());
    }
}

#[test]
fn a_press_before_the_first_protected_frame_cannot_grant_on_release() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000305");
    window.attach_host(chat);
    window.mutator.select_chat(chat);
    window.focus();
    window.draw();
    while window.host_request().is_some() {}
    let share =
        middle(diagnostic_consent_layout(window.mutator.width, window.mutator.height).share);
    window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    window.mutator.frames.invalidate();
    window.press_and_hold(share);
    window.draw();
    assert!(window.mutator.card_presented());
    window.let_go(share);
    assert!(window.host_request().is_none());
    window.click(share);
    assert!(matches!(
        window
            .host_request()
            .expect("the fresh click reaches the host")
            .command,
        ChatHostWireCommand::DiagnosticDecision {
            decision: DiagnosticDecisionWire::ShareOnce,
            ..
        }
    ));
    assert!(window.host_request().is_none());
}

#[test]
fn a_pending_gpu_readback_does_not_withdraw_a_card() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let chat = window.store_chat("00000000000000000000000000000306");
    window.mutator.select_chat(chat);
    window.draw();
    window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    window.mutator.frames.invalidate();
    window.draw();
    assert!(window.mutator.card_presented());
    let source = crate::gpu::test_readback::Source::default();
    window.mutator.injected_gpu_readback = Some(source.clone());
    window.mutator.chats[chat].shared.pending_diagnostic = None;
    window.mutator.frames.invalidate();
    window.draw();
    assert!(window.mutator.pending_gpu_frame.is_some());
    assert!(window.mutator.declared_host_card);
    assert!(!window.mutator.card_presented());
    window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    window.mutator.frames.invalidate();
    source.ready([1, 2, 3, 255]);
    assert_eq!(window.host_card_commits(), [true]);
    assert!(window.mutator.pending_gpu_frame.is_none());
    assert!(window.mutator.card_presented());
}

#[test]
fn trusted_mask_marks_protected_header_and_cards_and_survives_partial_repaint() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::capture();
    let mut probe = Snapshot::default();
    probe.preferences.theme = theme::ThemeName::new(theme::probe::NAME).unwrap();
    probe.theme = Some(Arc::new(theme::probe::published()));
    appearance::adopt(probe);

    let mut window = HeadlessMutator::open();
    window.mutator.record_trusted_mask = true;
    let chat = window.store_chat("00000000000000000000000000000307");
    window.mutator.select_chat(chat);
    window.focus();
    window.draw();

    let header = crate::HeaderLayout::new(window.mutator.sidebar_width, window.mutator.width);
    let vm = middle(header.vm());
    let (width, height, mask) = window
        .mutator
        .last_presented_trusted_mask
        .clone()
        .expect("trusted mask recorded");
    assert_eq!(mask.len(), (width * height) as usize);
    let trusted_at =
        |mask: &[u8], (x, y): (f64, f64)| mask[y as usize * width as usize + x as usize] != 0;
    assert!(
        trusted_at(&mask, vm),
        "protected header VM button must be marked trusted"
    );
    assert!(
        !trusted_at(&mask, (20.0, 120.0)),
        "untrusted sidebar pixels must stay unmarked"
    );

    // Partial repaint after typing in the message box keeps the undamaged
    // header VM control trusted without losing its mask.
    window.type_text("hello");
    window.draw();
    let (_, _, partial_mask) = window
        .mutator
        .last_presented_trusted_mask
        .clone()
        .expect("trusted mask kept across partial repaint");
    assert!(
        trusted_at(&partial_mask, vm),
        "undamaged protected header control stays trusted across partial repaint"
    );
    assert!(
        !trusted_at(&partial_mask, (20.0, 120.0)),
        "untrusted sidebar stays unmarked after partial repaint"
    );

    // Presenting a host decision card marks the card area trusted.
    window.mutator.chats[chat].shared.pending_diagnostic = Some(test_diagnostic_consent_wire());
    window.mutator.frames.invalidate();
    window.draw();
    let card_layout = diagnostic_consent_layout(window.mutator.width, window.mutator.height);
    let (_, _, card_mask) = window
        .mutator
        .last_presented_trusted_mask
        .clone()
        .expect("trusted mask recorded for diagnostic card");
    assert!(
        trusted_at(&card_mask, middle(card_layout.share)),
        "protected diagnostic card button must be marked trusted"
    );
}
