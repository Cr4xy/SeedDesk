//! Deterministic tests for desktop shell retained scene graph emission,
//! incremental binary delta diffing, privacy isolation, engine-evaluated
//! motion tracks, and Original theme zero-effect invariants.

use super::retained_scene::{
    bundle_resource_id, bundle_shader_id, checkpoint_is_current, chrome_paint_order,
    coalesced_solid_count, fnv1a_64, material_shader_id, reset_session, restore_session_checkpoint,
    session_checkpoint, static_segment_builds, still_material_shader_id, PaintedChrome,
    CAPTURE_SCENE_ID, GROUP_FOREGROUND, GROUP_LIVING_BACKGROUND, GROUP_PARTICLES,
    GROUP_PARTICLES_DESKTOP, GROUP_PARTICLES_WINDOWS, GROUP_POINTER_FLAIR, GROUP_SCREEN_EFFECT,
    GROUP_SHELL_CHROME, GROUP_SHELL_CONTROLS, PARTICLES_MATERIAL_URI, VISIBLE_SCENE_ID,
};
use super::*;
use seeddesk_core::desktop_protocol::{
    BackdropBlur as ProtocolBackdropBlur, BoxCorner, BoxShape, DesktopServiceOrigin,
    DesktopServiceProcess, DesktopServiceRequestSource, ParticleLayer, RasterImage, SceneBackdrop,
    ScenePrimitive, SceneRect,
};
use seeddesk_scene::{
    decode_batch, AnimationTrack, FrameEvalContext, LiveSource, NodeId, NodeKind, SceneBudget,
    SceneDelta, SceneId, SceneTree, Transform3D,
};
use seeddesk_ui::appearance::theme::{named, Published, Theme, ThemeName};
use seeddesk_ui::appearance::{self as visual, Snapshot};

struct AppearanceGuard {
    previous: Snapshot,
    previous_available: Option<Arc<seeddesk_ui::appearance::theme::repository::AvailableThemes>>,
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        if let Some(available) = self.previous_available.take() {
            seeddesk_ui::appearance::theme::repository::adopt_available(available);
        }
        visual::adopt(self.previous.clone());
        reset_session();
        forget_pointer_flair();
        forget_title_live();
        particles::forget_for_tests();
    }
}

fn adopt_theme(theme: Theme, configure: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    let previous = visual::current();
    let mut snapshot = previous.clone();
    snapshot.preferences.theme = ThemeName::new(&theme.name).expect("valid theme name");
    snapshot.theme = Some(Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: theme.resolved(snapshot.preferences.accent),
    }));
    configure(&mut snapshot);
    visual::adopt(snapshot);
    reset_session();
    forget_pointer_flair();
    forget_title_live();
    particles::forget_for_tests();
    AppearanceGuard {
        previous,
        previous_available: None,
    }
}

fn adopt_repository(name: &str, configure: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    use seeddesk_ui::appearance::theme::repository::{
        self, AvailableThemes, RepositoryTheme, RepositoryThemes, RequestedAccess,
    };
    let previous = visual::current();
    let previous_available = Some(repository::available());
    let base = named(name).expect("theme ships");
    let entries = RepositoryThemes {
        schema: repository::CATALOGUE_SCHEMA,
        themes: vec![RepositoryTheme {
            repository: "demo".into(),
            id: name.into(),
            commit: "a".repeat(40),
            request: Some(RequestedAccess {
                source_sha256: "b".repeat(64),
                run_module: true,
                draw_overlay: true,
                read_screen: true,
                read_pointer: true,
                react_to_windows: true,
                deform_windows: true,
                link_controls: true,
            }),
            theme: base,
        }],
    };
    let available = Arc::new(AvailableThemes::of(&entries, None));
    repository::adopt_available(Arc::clone(&available));
    let reference = format!("repository:demo:{name}");
    let theme = available
        .resolve(&reference)
        .expect("repository test theme registered");
    let mut snapshot = previous.clone();
    snapshot.preferences.theme = ThemeName::new(&reference).expect("valid repository theme name");
    snapshot.preferences.screen_effects = true;
    snapshot.preferences.high_contrast = false;
    snapshot.preferences.reduced_motion = false;
    configure(&mut snapshot);
    snapshot.theme = Some(Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: theme.resolved(snapshot.preferences.accent),
    }));
    visual::adopt(snapshot);
    reset_session();
    forget_pointer_flair();
    forget_title_live();
    particles::forget_for_tests();
    AppearanceGuard {
        previous,
        previous_available,
    }
}

fn decode_tree_from_reset(
    payload: &seeddesk_core::desktop_protocol::RetainedScenePayload,
) -> SceneTree {
    assert!(payload.is_full_reset, "expected full reset payload");
    let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default())
        .expect("retained scene delta must decode cleanly");
    assert_eq!(batch.scene_id, SceneId(u64::from(payload.scene_id)));
    assert!(matches!(
        batch.deltas.first(),
        Some(SceneDelta::Reset { scene_id }) if *scene_id == SceneId(u64::from(payload.scene_id))
    ));
    let mut tree = SceneTree::new(SceneId(u64::from(payload.scene_id)));
    tree.apply_batch(batch)
        .expect("full reset batch must apply cleanly to SceneTree");
    tree
}

fn apply_incremental(
    tree: &mut SceneTree,
    payload: &seeddesk_core::desktop_protocol::RetainedScenePayload,
) -> seeddesk_scene::SceneDeltaBatch {
    assert!(!payload.is_full_reset, "expected incremental delta payload");
    let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default())
        .expect("incremental delta must decode cleanly");
    assert!(!batch
        .deltas
        .iter()
        .any(|d| matches!(d, SceneDelta::Reset { .. })));
    tree.apply_batch(batch.clone())
        .expect("incremental batch must apply cleanly to retained SceneTree");
    batch
}

fn adopt_with_effects(theme: Theme, configure: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    adopt_theme(theme, |snapshot| {
        snapshot.preferences.screen_effects = true;
        snapshot.preferences.high_contrast = false;
        snapshot.preferences.reduced_motion = false;
        configure(snapshot);
    })
}

fn adopt_shipped(name: &str, configure: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    adopt_with_effects(named(name).expect("theme ships"), configure)
}

fn visible_payload(state: &DesktopState) -> seeddesk_core::desktop_protocol::RetainedScenePayload {
    state
        .appearance
        .gpu_scene
        .retained_scene
        .clone()
        .expect("visible retained scene emitted")
}

fn capture_payload(state: &DesktopState) -> seeddesk_core::desktop_protocol::RetainedScenePayload {
    state
        .appearance
        .gpu_scene
        .capture_retained_scene
        .clone()
        .expect("capture retained scene emitted")
}

fn follow_payload(
    tree: &mut SceneTree,
    payload: &seeddesk_core::desktop_protocol::RetainedScenePayload,
) {
    if payload.is_full_reset {
        *tree = decode_tree_from_reset(payload);
    } else {
        let _ = apply_incremental(tree, payload);
    }
}

fn reset_and_emit(state: &mut DesktopState, drawn: &[shown_text::Drawn]) {
    reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    super::retained_scene::emit_desktop_scenes(state, drawn, drawn, &[]);
}

fn fresh_emit(state: &mut DesktopState) {
    let drawn = compose_scene(state, None, SceneDetail::IMAGES).drawn;
    reset_and_emit(state, &drawn);
}

fn has_material_pass(tree: &SceneTree) -> bool {
    tree.nodes()
        .values()
        .any(|node| matches!(node.kind, NodeKind::MaterialPass { .. }))
}

fn has_shader(tree: &SceneTree, target: seeddesk_scene::ShaderId) -> bool {
    tree.nodes().values().any(
        |node| matches!(node.kind, NodeKind::MaterialPass { shader_id, .. } if shader_id == target),
    )
}

fn root_children(tree: &SceneTree) -> Vec<NodeId> {
    match &tree.node(tree.root().unwrap()).unwrap().kind {
        NodeKind::Group { children, .. } => children.clone(),
        _ => panic!("root is Group"),
    }
}

fn rect_f(rect: Rect) -> seeddesk_scene::RectF {
    seeddesk_scene::RectF::new(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    )
}

fn has_live_source(node: &seeddesk_scene::SceneNode, wanted: LiveSource) -> bool {
    node.animations.iter().any(
        |binding| matches!(binding.track, AnimationTrack::Live { source, .. } if source == wanted),
    )
}

fn screen_shaders(tree: &SceneTree) -> Vec<seeddesk_scene::ShaderId> {
    layer_children(tree, GROUP_SCREEN_EFFECT)
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::MaterialPass { shader_id, .. } => Some(shader_id),
            _ => None,
        })
        .collect()
}

fn menu_button_center(state: &DesktopState) -> Point {
    let menu_btn = menu_button_rect(ShellOutput::sized(state.outputs[0]));
    Point {
        x: f64::from(menu_btn.x + menu_btn.width / 2),
        y: f64::from(menu_btn.y + menu_btn.height / 2),
    }
}

fn add_second_display(state: &mut DesktopState) {
    let mut second = state.outputs[0];
    second.x = state.outputs[0].right();
    state.outputs.push(second);
    let mut display = state.displays[0].clone();
    display.name = "card0-DP-2".into();
    display.primary = false;
    state.displays.push(display);
}

fn lock_desktop(state: &mut DesktopState) {
    update_generation_state(state, |generation| {
        generation.lock = Some(Lock::default());
    });
    refresh_scene(state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
}

fn shutdown_confirmation(output: usize) -> ShutdownState {
    ShutdownState::Confirmation(ShutdownConfirmation {
        owner: *GENERATION_PROCESS_IDENTITY,
        output,
        restore_focus: None,
        choice: ShutdownConfirmationChoice::Cancel,
    })
}

fn base_desktop_state() -> DesktopState {
    let mut state = crate::desktop::tests::click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    state
}

#[test]
fn initial_full_reset_and_compact_incremental_delta_on_hover_and_idle() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();

    refresh_scene(&mut state);
    let first = visible_payload(&state);
    assert_eq!(first.scene_id, VISIBLE_SCENE_ID.0 as u32);
    assert!(first.is_full_reset);
    assert!(!first.has_active_animations);
    let mut mirror = decode_tree_from_reset(&first);
    assert!(mirror.len() > 4, "retained scene must carry shell nodes");

    refresh_scene(&mut state);
    let idle = visible_payload(&state);
    assert_eq!(idle.revision, first.revision);
    assert_eq!(idle.delta_bytes, first.delta_bytes);
    assert!(!idle.has_active_animations);

    state.pointer = menu_button_center(&state);
    refresh_scene(&mut state);
    let hovered = visible_payload(&state);
    assert_eq!(hovered.scene_id, VISIBLE_SCENE_ID.0 as u32);
    assert!(!hovered.is_full_reset);
    assert_eq!(hovered.revision, first.revision + 1);
    let full_json_solids_bytes = serde_json::to_vec(&state.scene)
        .expect("serialize solids")
        .len();
    assert!(
        hovered.delta_bytes.len() < first.delta_bytes.len() / 2,
        "incremental hover delta ({} bytes) should be much smaller than full reset ({} bytes)",
        hovered.delta_bytes.len(),
        first.delta_bytes.len()
    );
    assert!(
        hovered.delta_bytes.len() < full_json_solids_bytes,
        "incremental hover delta ({} bytes) should be smaller than full JSON solids ({} bytes)",
        hovered.delta_bytes.len(),
        full_json_solids_bytes
    );

    let batch = apply_incremental(&mut mirror, &hovered);
    assert!(
        batch.deltas.len() < mirror.len(),
        "incremental delta should only touch changed nodes ({} deltas vs {} total nodes)",
        batch.deltas.len(),
        mirror.len()
    );

    // Follow the same tree across a real Menu press. Scaling an extra
    // copy of the button towards the origin painted it above the bar.
    use crate::desktop::tests::{pointer_down_event, pointer_up_event, validated_event};
    for name in ["afterglow", "kintsugi"] {
        let _theme = adopt_shipped(name, |_| {});
        let mut state = base_desktop_state();
        refresh_scene(&mut state);
        let mut last = visible_payload(&state);
        let mut tree = decode_tree_from_reset(&last);
        let at = menu_button_center(&state);
        state.pointer = at;
        refresh_scene(&mut state);
        let mut check = |state: &DesktopState| {
            let payload = visible_payload(state);
            if payload.revision != last.revision {
                follow_payload(&mut tree, &payload);
                last = payload;
            }
            assert_no_second_face(&tree);
        };
        check(&state);
        state = validated_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, at));
        check(&state);
        state = validated_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, at));
        assert!(open_menu_output(&state).is_some(), "{name}");
        check(&state);
    }
}

fn assert_no_second_face(tree: &SceneTree) {
    // The eased colour belongs to the original control, including its clip,
    // never an extra rectangle scaling about the desktop origin.
    let children = layer_children(tree, GROUP_SHELL_CHROME);
    assert!(!children.is_empty());
    assert!(children.iter().all(|node| {
        node.animations.iter().all(|binding| {
            !matches!(
                binding.property,
                seeddesk_scene::AnimatableProperty::FillColor
                    | seeddesk_scene::AnimatableProperty::ScaleX
                    | seeddesk_scene::AnimatableProperty::ScaleY
            )
        })
    }));
}

#[test]
fn round_trip_decode_preserves_sdf_box_backdrop_material_glyph_run_and_control_anchor() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = base_desktop_state();
    // Open Start menu so shaped boxes, labels (GlyphRun/ShownLine), rasters,
    // and menu control anchors are composed alongside the bar.
    update_generation_state(&mut state, |generation| {
        generation.menu_output = Some(0);
    });
    refresh_scene(&mut state);

    // Also verify placed BackdropBlur round-trip explicitly (themes without
    // translucent veils on the default desk still forward BackdropBlur whenever
    // present in `gpu_scene.scene_backdrops` / `gpu_scene.scene`).
    state
        .appearance
        .gpu_scene
        .scene_backdrops
        .push(SceneBackdrop {
            solid_elements_before: 0,
            value: ProtocolBackdropBlur {
                shape: BoxShape {
                    rectangle: SceneRect::from_logical(Rect {
                        x: 16,
                        y: 16,
                        width: 240,
                        height: 120,
                    }),
                    corners: [BoxCorner::Radius(8 * SCENE_UNITS_PER_PIXEL as u32); 4],
                },
                blur_radius: 12 * SCENE_UNITS_PER_PIXEL as u32,
                tint: [20, 30, 40, 128],
            },
            clip: Vec::new(),
        });
    state
        .appearance
        .gpu_scene
        .scene
        .push(ScenePrimitive::Backdrop(ProtocolBackdropBlur {
            shape: BoxShape {
                rectangle: SceneRect::from_logical(Rect {
                    x: 40,
                    y: 40,
                    width: 120,
                    height: 60,
                }),
                corners: [BoxCorner::Square; 4],
            },
            blur_radius: 6 * SCENE_UNITS_PER_PIXEL as u32,
            tint: [10, 15, 20, 96],
        }));
    fresh_emit(&mut state);
    let tree = decode_tree_from_reset(&visible_payload(&state));

    let has_sdf_box = tree.nodes().values().any(|node| {
        matches!(
            node.kind,
            NodeKind::SdfBox { .. } | NodeKind::SolidRuns { .. }
        )
    });
    let has_backdrop = tree
        .nodes()
        .values()
        .any(|node| matches!(node.kind, NodeKind::BackdropBlur { .. }));
    let has_glyph_run = tree.nodes().values().any(|node| {
        matches!(
            &node.kind,
            NodeKind::GlyphRun {
                shown_line: Some(line),
                ..
            } if !line.text.is_empty()
        )
    });
    let has_control_anchor = tree.nodes().values().any(|node| {
        matches!(
            &node.kind,
            NodeKind::ControlAnchorNode { control_id, .. } if control_id.ends_with(":menu")
        )
    });
    let has_living_bg_pass = has_shader(&tree, material_shader_id("seeddesk:background/starfield"));
    let has_screen_fx_pass = tree.nodes().values().any(|node| {
        matches!(
            &node.kind,
            NodeKind::MaterialPass { inputs, .. }
                if inputs.contains(&seeddesk_scene::MaterialInput::Backdrop)
        )
    });

    assert!(has_sdf_box, "decoded tree must contain SdfBox nodes");
    assert!(has_backdrop, "decoded tree must contain BackdropBlur nodes");
    assert!(
        has_glyph_run,
        "decoded tree must contain GlyphRun nodes carrying ShownLine metadata"
    );
    assert!(
        !tree.collect_shown_text().is_empty(),
        "SceneTree::collect_shown_text must return copyable shell lines"
    );
    assert!(
        has_control_anchor,
        "decoded tree must contain stable ControlAnchorNode entries"
    );
    assert!(
        tree.collect_control_anchors()
            .iter()
            .any(|anchor| anchor.name == "Menu"),
        "SceneTree::collect_control_anchors must include Menu button"
    );
    assert!(
        has_living_bg_pass,
        "sci-fi theme must emit starfield living background MaterialPass"
    );
    assert!(
        has_screen_fx_pass,
        "sci-fi theme must emit screen effect MaterialPass sampling Backdrop"
    );
}

fn open_administrator_prompt(state: &mut DesktopState) {
    let pid = 4242;
    let start_ticks = 42_420;
    let body = serde_json::to_vec(&crate::polkit::RelayCall::Authentication {
        version: crate::polkit::RELAY_VERSION,
        conversation: 77,
        process_pid: pid,
        process_start_ticks: start_ticks,
        action: "secret administrative action".to_owned(),
        account: "seedtest".to_owned(),
        prompt: "Password".to_owned(),
        notes: Vec::new(),
        info_only: false,
        factor_error: false,
    })
    .unwrap();
    let _ = handle_desktop_service_request(
        state,
        901,
        DesktopServiceRequestSource::ActiveDesktop,
        SEEDTERM_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 7 },
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 900,
                start_ticks: 9_000,
                program: "/usr/lib/seeddesk/seeddesk-desktop".to_owned(),
            },
            delegated: Some(DesktopServiceProcess {
                pid,
                start_ticks,
                program: "/usr/bin/pkcheck".to_owned(),
            }),
            bus_application_id: Some(SEEDTERM_APPLICATION_ID.to_owned()),
        },
        body,
        false,
    );
}

#[test]
fn an_administrator_prompt_draws_no_theme_effect_and_protects_every_display() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let _secret = crate::polkit::hold_test_secret();
    let mut state = base_desktop_state();
    state.outputs = vec![
        Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        },
        Rect {
            x: 1280,
            y: 0,
            width: 1280,
            height: 800,
        },
    ];
    crate::desktop::tests::rehome_displays(&mut state);
    let subject = state.outputs[0];
    assert!(particles::sustain_every_event_for_tests(&state, subject));
    refresh_scene(&mut state);

    // The theme's own living background stays, drawn under the opaque curtain.
    let living = [
        material_shader_id("seeddesk:background/starfield"),
        still_material_shader_id("seeddesk:background/starfield"),
    ];
    let theme_passes = |tree: &SceneTree| {
        tree.nodes()
            .values()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::MaterialPass { shader_id, .. } if !living.contains(&shader_id)
                )
            })
            .count()
    };
    let mut visible = decode_tree_from_reset(&visible_payload(&state));
    let mut capture = decode_tree_from_reset(&capture_payload(&state));
    assert!(theme_passes(&visible) > 0);
    assert!(state.appearance.gpu_scene.effect.is_some());
    assert!(!state.appearance.gpu_scene.particles.is_empty());

    open_administrator_prompt(&mut state);
    refresh_scene(&mut state);
    assert!(generation_state(&state).authentication.is_some());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    follow_payload(&mut visible, &visible_payload(&state));
    follow_payload(&mut capture, &capture_payload(&state));
    assert_eq!(theme_passes(&visible), 0);
    assert!(state.appearance.gpu_scene.effect.is_none());
    assert!(state.appearance.gpu_scene.particles.is_empty());
    let anchors = visible.collect_control_anchors();
    for output in &state.outputs {
        assert_eq!(
            anchors
                .iter()
                .filter(|anchor| anchor.name == "Administrator prompt"
                    && anchor.role == seeddesk_scene::AUTHENTICATION_CONTROL_ROLE
                    && anchor.bounds == rect_f(*output))
                .count(),
            1,
            "{output:?}"
        );
    }
    assert!(capture.collect_control_anchors().is_empty());

    update_generation_state(&mut state, |generation| generation.authentication = None);
    refresh_scene(&mut state);
    follow_payload(&mut visible, &visible_payload(&state));
    assert!(theme_passes(&visible) > 0);
    assert!(state.appearance.gpu_scene.effect.is_some());
    assert!(
        state.appearance.gpu_scene.particles.is_empty(),
        "what flew when the prompt opened does not come back"
    );
    assert!(!visible
        .collect_control_anchors()
        .iter()
        .any(|anchor| anchor.name == "Administrator prompt"));
}

#[test]
fn administrator_controls_and_hit_areas_stay_identical_across_live_theme_changes() {
    let _secret = crate::polkit::hold_test_secret();
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    open_administrator_prompt(&mut state);
    for contrast in [false, true] {
        let mut render = |theme: Theme| {
            let _theme = adopt_theme(theme, |snapshot| {
                snapshot.preferences.high_contrast = contrast;
            });
            refresh_scene(&mut state);
            let generation = generation_state(&state);
            let prompt = generation.authentication.as_ref().unwrap();
            let layout = polkit_prompt_layout(&state, prompt).unwrap();
            let output = SceneRect::from_logical(state.outputs[prompt.output]);
            let curtain = state
                .scene
                .iter()
                .position(|solid| {
                    solid.pointer_opaque && solid.rectangle == output && solid.rgba[3] == 255
                })
                .expect("the prompt has its own opaque curtain");
            assert!(curtain > 0);
            let boxes: Vec<_> = state
                .appearance
                .gpu_scene
                .scene_boxes
                .iter()
                .filter(|placed| placed.solid_elements_before as usize <= curtain)
                .cloned()
                .collect();
            (layout, state.scene[..=curtain].to_vec(), boxes)
        };
        let original = render(Theme::original());
        for name in ["paper", "kohaku", "sci-fi"] {
            let mut theme = named(name).unwrap();
            // Move the Paste target if layout were to follow this theme.
            theme.typography.shell.detail.line_height = 83;
            let actual = render(theme);
            assert_eq!(actual.0, original.0, "{name}, contrast={contrast}");
            assert!(actual.1 == original.1, "paint: {name}, contrast={contrast}");
            assert_eq!(actual.2, original.2, "{name}, contrast={contrast}");
        }
    }
}

#[test]
fn display_confirmation_and_media_warning_keep_their_panels_and_buttons() {
    for display in [true, false] {
        let render = |theme: Theme| {
            let _guard = adopt_theme(theme, |snapshot| snapshot.preferences.high_contrast = true);
            let mut state = base_desktop_state();
            if display {
                state.display_change = DisplayChange::Pending {
                    id: 7,
                    remaining_millis: 15_000,
                };
            } else {
                update_generation_state(&mut state, |generation| {
                    queue_media_warning(generation, 0, None, vec!["Audio stopped".into()]);
                });
            }
            refresh_scene(&mut state);
            let targets = if display {
                display_confirmation_layout(state.outputs[0])
            } else {
                let (_, panel, keep, stop) = media_warning_layout(&state).unwrap();
                (panel, keep, stop)
            };
            let panel = SceneRect::from_logical(targets.0);
            let end = state
                .scene
                .iter()
                .position(|solid| solid.rectangle == panel && solid.pointer_opaque)
                .expect("the protected panel claims its whole area");
            assert!(end > 0 && shown_text::private_input_shown(&state));
            (targets, state.scene[..=end].to_vec())
        };
        let original = render(Theme::original());
        let mut light = named("paper").unwrap();
        light.spacing.shell.shutdown_panel_margin = 350;
        let changed = render(light);
        assert_eq!(changed.0, original.0);
        assert!(changed.1 == original.1, "display confirmation: {display}");
    }
}

/// Vary typography and target sizes as well as skins, so moving only
/// the hit areas or only the painted controls would both be observable.
fn changed_session_theme(name: &str) -> Theme {
    let mut theme = named(name).unwrap();
    let spacing = &mut theme.spacing.shell;
    spacing.lock_field_width = 240;
    spacing.lock_switch_user_height = 55;
    spacing.shutdown_button_height = 56;
    spacing.shutdown_panel_margin = 80;
    theme.typography.shell.body.line_height = 36;
    theme.typography.shell.clock.line_height = 100;
    theme
}

#[test]
fn lock_and_shutdown_controls_resist_theme_changes_in_both_projections() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    state.power.switch_user_available = true;
    lock_desktop(&mut state);
    for shutdown in [false, true] {
        if shutdown {
            update_generation_state(&mut state, |g| {
                g.lock = None;
                g.shutdown = Some(shutdown_confirmation(0));
            });
        }
        for contrast in [false, true] {
            let mut render = |theme: Theme| {
                let _theme = adopt_theme(theme, |s| s.preferences.high_contrast = contrast);
                refresh_scene(&mut state);
                let output = state.outputs[0];
                let lock = (!shutdown).then(|| {
                    let rows = lock_keyboard_rows(&state);
                    let access = keyboard_presentation(&state).geometry().access;
                    assert!(!rows.is_empty() && !access.is_empty());
                    (
                        lock_layout(output).unwrap(),
                        lock_switch_user_button_at(&state).unwrap(),
                        rows,
                        access,
                    )
                });
                let targets = (lock, shutdown_confirmation_layout(output).unwrap());
                let gpu = &state.appearance.gpu_scene;
                let paint = (
                    state.scene.clone(),
                    state.scene_rasters.clone(),
                    gpu.scene_boxes.clone(),
                    state.capture_scene.clone(),
                    state.capture_scene_rasters.clone(),
                    gpu.capture_boxes.clone(),
                );
                (targets, paint)
            };
            let original = render(Theme::original());
            for name in ["paper", "kohaku"] {
                let actual = render(changed_session_theme(name));
                assert_eq!(actual.0, original.0);
                assert!(
                    actual.1 == original.1,
                    "{name}, shutdown={shutdown}, contrast={contrast}"
                );
            }
        }
    }
}

#[test]
fn keyboard_and_shutdown_progress_keep_their_targets_over_a_themed_desktop() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    for keyboard in [true, false] {
        let mut state = base_desktop_state();
        if keyboard {
            update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = true);
        } else {
            update_generation_state(&mut state, |g| g.shutdown = Some(shutdown_confirmation(0)));
            confirm_shutdown(&mut state);
            update_generation_state(&mut state, |g| {
                let Some(ShutdownState::Running(transaction)) = &mut g.shutdown else {
                    panic!("the confirmation starts a transaction");
                };
                transaction.stage = ShutdownProgressStage::NeedsAttention;
            });
        }
        for contrast in [false, true] {
            let mut render = |theme: Theme| {
                let _theme = adopt_theme(theme, |s| s.preferences.high_contrast = contrast);
                refresh_scene(&mut state);
                let keys = keyboard_presentation(&state).panel;
                let progress = shutdown_progress_layout(
                    state.outputs[0],
                    ShutdownProgressStage::NeedsAttention,
                )
                .unwrap();
                let panel = if keyboard {
                    let keys = keys.as_ref().expect("visible keyboard");
                    assert!(!keys.rows.is_empty());
                    keys.panel
                } else {
                    assert!(progress.anyway.is_some() && progress.wait.is_some());
                    progress.panel
                };
                let top = |elements: &[SolidSceneElement]| {
                    let end = elements
                        .iter()
                        .position(|solid| {
                            solid.pointer_opaque
                                && solid.rectangle == SceneRect::from_logical(panel)
                        })
                        .expect("the panel claims its area");
                    assert!(end > 0 && end + 1 < elements.len());
                    elements[..=end].to_vec()
                };
                (
                    (keys, progress),
                    top(&state.scene),
                    top(&state.capture_scene),
                )
            };
            let original = render(Theme::original());
            let changed = render(changed_session_theme("paper"));
            assert_eq!(changed.0, original.0);
            assert!(
                changed.1 == original.1 && changed.2 == original.2,
                "keyboard={keyboard}, contrast={contrast}"
            );
        }
    }
}

#[test]
fn local_effects_pause_for_dialogs_and_keys_without_replaying_the_dismissing_press() {
    use super::retained_scene::GROUP_TITLE_BAR_LIVE;
    use seeddesk_core::renderer_protocol::DESKTOP_DECORATION_TAG;

    enum Input {
        Dialog,
        Keyboard,
        Card,
        Field,
    }

    // Built-in themes and user pointer effects keep running over cards,
    // sensitive fields, the On-screen Keyboard and ordinary dialogs, pausing
    // only on exclusive planes and credential prompts.
    {
        let _guard = adopt_shipped("sci-fi", |snapshot| {
            snapshot.preferences.pointer_swing.enabled = true;
            snapshot.preferences.pointer_companion.enabled = true;
        });
        let mut state = two_display_state();
        state.pointer_cursor = PointerCursor::Default;
        refresh_scene(&mut state);
        for input in [Input::Dialog, Input::Keyboard, Input::Card, Input::Field] {
            assert!(state.appearance.gpu_scene.effect.is_some());
            assert!(!shown_text::private_input_shown(&state));
            pointer_flair::note_press(&state, state.pointer);
            assert_ne!(pointer_flair_counts().0, 0);
            assert!(particles::sustain_every_event_for_tests(
                &state,
                state.outputs[0]
            ));
            reset_session();
            state.appearance.gpu_scene.retained_scene = None;
            refresh_scene(&mut state);
            let mut tree = decode_tree_from_reset(&visible_payload(&state));
            assert!(tree.node(GROUP_POINTER_FLAIR).is_some());
            match input {
                Input::Keyboard => update_generation_state(&mut state, |generation| {
                    generation.onscreen_keyboard_visible = true;
                }),
                Input::Dialog => update_generation_state(&mut state, |generation| {
                    generation.shutdown = Some(shutdown_confirmation(1));
                }),
                Input::Card => state.target_geometry.host_card_shown = true,
                Input::Field => state.target_geometry.caret_sensitive = true,
            }
            refresh_scene(&mut state);
            assert!(shown_text::private_input_shown(&state));
            assert!(state.appearance.gpu_scene.effect.is_some());
            assert!(!state.appearance.gpu_scene.particles.is_empty());
            assert_ne!(pointer_flair_counts().0, 0);
            assert!(state.appearance.cursor_swing.is_some());
            assert!(state.appearance.cursor_companion.is_some());
            follow_payload(&mut tree, &visible_payload(&state));
            assert!(tree.node(GROUP_POINTER_FLAIR).is_some());
            state.target_geometry.host_card_shown = false;
            state.target_geometry.caret_sensitive = false;
            update_generation_state(&mut state, |generation| {
                generation.onscreen_keyboard_visible = false;
                generation.shutdown = None;
            });
            refresh_scene(&mut state);
            assert!(!shown_text::private_input_shown(&state));
        }
        // Exclusive planes (e.g. lock screen) pause every theme and pointer effect.
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default());
        });
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(state.appearance.gpu_scene.effect.is_none());
        assert!(state.appearance.gpu_scene.particles.is_empty());
        assert_eq!(pointer_flair_counts(), (0, 0));
        assert!(state.appearance.cursor_swing.is_none());
        assert!(state.appearance.cursor_companion.is_none());
        assert!(state.appearance.cursor_comet.is_none());
    }

    // External Asset Repository themes still pause their own screen effects,
    // particles, pointer flair and desktop decorations over dialogs, the
    // On-screen Keyboard, cards and sensitive fields without replaying the
    // dismissing press, while SeedDesk's own user pointer effects keep running.
    let _guard = adopt_repository("sci-fi", |snapshot| {
        snapshot.preferences.pointer_swing.enabled = true;
        snapshot.preferences.pointer_companion.enabled = true;
    });
    let mut state = two_display_state();
    state.pointer_cursor = PointerCursor::Default;
    refresh_scene(&mut state);
    for input in [Input::Dialog, Input::Keyboard, Input::Card, Input::Field] {
        assert!(state.appearance.gpu_scene.effect.is_some());
        assert!(!shown_text::private_input_shown(&state));
        pointer_flair::note_press(&state, state.pointer);
        assert_ne!(pointer_flair_counts().0, 0);
        assert!(particles::sustain_every_event_for_tests(
            &state,
            state.outputs[0]
        ));
        reset_session();
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        let mut tree = decode_tree_from_reset(&visible_payload(&state));
        assert!(tree.node(GROUP_POINTER_FLAIR).is_some());
        match input {
            Input::Keyboard => update_generation_state(&mut state, |generation| {
                generation.onscreen_keyboard_visible = true;
            }),
            Input::Dialog => update_generation_state(&mut state, |generation| {
                generation.shutdown = Some(shutdown_confirmation(1));
            }),
            Input::Card => state.target_geometry.host_card_shown = true,
            Input::Field => state.target_geometry.caret_sensitive = true,
        }
        refresh_scene(&mut state);
        assert!(shown_text::private_input_shown(&state));
        assert!(state.appearance.gpu_scene.effect.is_none());
        assert!(state.appearance.gpu_scene.particles.is_empty());
        assert_eq!(pointer_flair_counts(), (0, 0));
        assert!(state.appearance.cursor_swing.is_some());
        assert!(state.appearance.cursor_companion.is_some());
        follow_payload(&mut tree, &visible_payload(&state));
        assert!(tree.node(GROUP_POINTER_FLAIR).is_none());
        assert!(tree.node(GROUP_TITLE_BAR_LIVE).is_none());
        assert!(tree.nodes().iter().all(|(id, node)| {
            id.0 >> 56 != u64::from(DESKTOP_DECORATION_TAG) || node.animations.is_empty()
        }));
        // The input is recorded before its policy can dismiss the surface.
        pointer_flair::note_motion(&state, state.pointer);
        pointer_flair::note_press(&state, state.pointer);
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        update_generation_state(&mut state, |generation| {
            generation.onscreen_keyboard_visible = false;
            generation.shutdown = None;
        });
        refresh_scene(&mut state);
        assert_eq!(pointer_flair_counts(), (0, 0));
        assert!(state.appearance.gpu_scene.particles.is_empty());
        assert!(state.appearance.gpu_scene.effect.is_some());
        assert!(!shown_text::private_input_shown(&state));
    }
}

/// For an Asset Repository theme, a program's window showing a SeedDesk card
/// or private field pauses the theme's pointer flair only on the display it
/// reaches, while theme programs stay paused on every display and SeedDesk's
/// own user pointer effects keep running everywhere. Built-in themes keep
/// running on both displays.
#[test]
fn a_card_pauses_the_shells_play_only_on_its_own_display() {
    let open = |area: Rect| Point {
        x: f64::from(area.x + area.width - 100),
        y: f64::from(area.y + area.height / 2),
    };
    {
        let _guard = adopt_shipped("sci-fi", |snapshot| {
            snapshot.preferences.pointer_swing.enabled = true;
        });
        let mut state = two_display_state();
        state.pointer_cursor = PointerCursor::Default;
        let (card_display, other) = (state.outputs[0], state.outputs[1]);
        state.target_geometry.host_card_shown = true;
        state.target_geometry.private_areas = vec![Rect {
            x: card_display.x + 10,
            y: card_display.y + 10,
            width: 200,
            height: 100,
        }];
        for pointer in [open(other), open(card_display)] {
            state.pointer = pointer;
            reset_session();
            state.appearance.gpu_scene.retained_scene = None;
            refresh_scene(&mut state);
            assert!(shown_text::private_input_shown(&state));
            assert!(state.appearance.gpu_scene.effect.is_some());
            assert!(state.appearance.cursor_swing.is_some());
            forget_pointer_flair();
            pointer_flair::note_press(&state, state.pointer);
            assert_ne!(pointer_flair_counts().0, 0);
        }
        state.target_geometry.private_areas.clear();
        state.pointer = open(other);
        refresh_scene(&mut state);
        assert!(state.appearance.gpu_scene.effect.is_some());
        assert!(state.appearance.cursor_swing.is_some());
        forget_pointer_flair();
        pointer_flair::note_press(&state, state.pointer);
        assert_ne!(pointer_flair_counts().0, 0);
    }

    let _guard = adopt_repository("sci-fi", |snapshot| {
        snapshot.preferences.pointer_swing.enabled = true;
    });
    let mut state = two_display_state();
    state.pointer_cursor = PointerCursor::Default;
    let (card_display, other) = (state.outputs[0], state.outputs[1]);
    state.target_geometry.host_card_shown = true;
    state.target_geometry.private_areas = vec![Rect {
        x: card_display.x + 10,
        y: card_display.y + 10,
        width: 200,
        height: 100,
    }];
    for (pointer, on_card_display) in [(open(other), false), (open(card_display), true)] {
        state.pointer = pointer;
        reset_session();
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        assert!(
            shown_text::theme_effects_paused(&state),
            "repository theme programs pause wherever the card is"
        );
        assert!(state.appearance.gpu_scene.effect.is_some());
        assert!(state.appearance.cursor_swing.is_some());
        forget_pointer_flair();
        pointer_flair::note_press(&state, state.pointer);
        assert_eq!(
            pointer_flair_counts().0 != 0,
            !on_card_display,
            "pointer on the card's display: {on_card_display}"
        );
    }
    // Where the card stands unknown, a repository theme pauses everywhere,
    // while SeedDesk's own pointer swing keeps running.
    state.target_geometry.private_areas.clear();
    state.pointer = open(other);
    refresh_scene(&mut state);
    assert!(state.appearance.gpu_scene.effect.is_none());
    assert!(state.appearance.cursor_swing.is_some());
    pointer_flair::note_press(&state, state.pointer);
    assert_eq!(pointer_flair_counts(), (0, 0));
}

/// A notice in the built-in style, the microphone's state beside the bar,
/// leaves built-in themes and user pointer effects running, while pausing
/// external Asset Repository screen effects.
#[test]
fn a_notice_leaves_the_pointers_play_alone() {
    for repository in [false, true] {
        let _guard = if repository {
            adopt_repository("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        } else {
            adopt_shipped("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        };
        let mut state = two_display_state();
        state.pointer_cursor = PointerCursor::Default;
        refresh_scene(&mut state);
        assert!(state.appearance.gpu_scene.effect.is_some());
        assert!(
            state.appearance.cursor_swing.is_some(),
            "the arrow swings before any notice shows"
        );
        show_feedback(
            &mut state,
            FeedbackKind::Microphone(MicrophoneNotice::Applied {
                input: Some("USB microphone".to_owned()),
                muted: true,
            }),
        );
        reset_session();
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        assert_eq!(
            state.appearance.gpu_scene.effect.is_none(),
            repository,
            "repository={repository}"
        );
        assert!(
            state.appearance.cursor_swing.is_some(),
            "the notice leaves the pointer swinging"
        );
        forget_pointer_flair();
        pointer_flair::note_press(&state, state.pointer);
        assert_ne!(pointer_flair_counts().0, 0, "the pointer's flair goes on");
    }
}

/// The warning badge drawn on the bar pauses screen effects, particles and
/// theme programs for external Asset Repository themes while leaving built-in
/// themes and SeedDesk's own pointer swing running; opening the interactive
/// warnings dialog pauses repository theme flair without stopping pointer swing.
#[test]
fn bar_warning_leaves_the_pointers_play_alone() {
    struct HeldWarnings;
    impl Drop for HeldWarnings {
        fn drop(&mut self) {
            WARNINGS.with(|warnings| *warnings.borrow_mut() = Arc::new(Vec::new()));
            RAW_WARNINGS.with(|warnings| *warnings.borrow_mut() = None);
            HELD_WARNINGS.with(|held| held.set(false));
        }
    }

    let _warnings = {
        HELD_WARNINGS.with(|held| held.set(true));
        WARNINGS.with(|current| {
            *current.borrow_mut() = Arc::new(vec![warnings::for_test(
                "updates",
                "Updates available",
                "A package can be updated",
            )]);
        });
        HeldWarnings
    };
    assert_eq!(warning_count(), 1);
    for (name, material) in [("sci-fi", "starfield"), ("kintsugi", "kintsugi")] {
        let _theme = adopt_shipped(name, |_| {});
        let mut desktop = two_display_state();
        refresh_scene(&mut desktop);
        let tree = decode_tree_from_reset(&visible_payload(&desktop));
        let sky = layer_children(&tree, GROUP_LIVING_BACKGROUND);
        assert!(
            sky.len() >= desktop.outputs.len(),
            "{name} must keep its living background"
        );
        let expected = material_shader_id(&format!("seeddesk:background/{material}"));
        assert_eq!(
            sky.iter()
                .filter(|node| matches!(
                    node.kind,
                    NodeKind::MaterialPass { shader_id, .. } if shader_id == expected
                ))
                .count(),
            desktop.outputs.len(),
            "{name} must keep its per-output living background pass"
        );
        assert!(desktop.appearance.gpu_scene.background_program.is_some());
    }

    for repository in [false, true] {
        let _guard = if repository {
            adopt_repository("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        } else {
            adopt_shipped("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        };
        let mut state = two_display_state();
        state.pointer_cursor = PointerCursor::Default;
        assert!(particles::sustain_every_event_for_tests(
            &state,
            state.outputs[0]
        ));
        reset_session();
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        assert!(shown_text::private_input_shown(&state));
        assert_eq!(
            shown_text::theme_effects_paused(&state),
            repository,
            "repository={repository}"
        );
        assert_eq!(
            state.appearance.gpu_scene.effect.is_none(),
            repository,
            "repository={repository}"
        );
        assert_eq!(
            state.appearance.gpu_scene.particles.is_empty(),
            repository,
            "repository={repository}"
        );
        assert!(
            state.appearance.cursor_swing.is_some(),
            "the bar warning leaves the pointer swinging"
        );
        forget_pointer_flair();
        pointer_flair::note_press(&state, state.pointer);
        assert_ne!(
            pointer_flair_counts().0,
            0,
            "the bar warning leaves the pointer's flair running"
        );

        // Opening the warnings panel itself is an interactive dialog: repository
        // themes pause flair there while built-in themes and pointer swing continue.
        update_generation_state(&mut state, |generation| {
            generation.warning_window = Some(WarningWindow {
                output: 0,
                first: 0,
            });
        });
        assert!(open_warning_window(&state).is_some());
        reset_session();
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        assert!(
            state.appearance.cursor_swing.is_some(),
            "the opened warnings dialog leaves user pointer swing running"
        );
        assert_eq!(
            pointer_flair_counts() == (0, 0),
            repository,
            "repository={repository}"
        );
    }
}

/// Active sharing indicators and the recording outline leave built-in themes
/// and user pointer swing running, and pause external Asset Repository screen
/// effects while still leaving pointer swing active; an exclusive portal prompt
/// pauses every theme and pointer effect alike.
#[test]
fn portal_sharing_indicator_and_recording_outline_leave_the_pointers_play_alone() {
    for repository in [false, true] {
        let _guard = if repository {
            adopt_repository("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        } else {
            adopt_shipped("sci-fi", |snapshot| {
                snapshot.preferences.pointer_swing.enabled = true;
            })
        };

        // Portal sharing indicator alone.
        let mut sharing = two_display_state();
        sharing.pointer_cursor = PointerCursor::Default;
        let output = sharing.outputs[0];
        let source = DesktopCaptureSource::Monitor {
            display: sharing.displays[0].name.clone(),
            region: output,
        };
        let capture = 91;
        sharing
            .captures
            .push(seeddesk_core::desktop_protocol::DesktopCapture {
                capture,
                width: u32::try_from(output.width).unwrap(),
                height: u32::try_from(output.height).unwrap(),
                frames_per_second: portal::PORTAL_FRAME_RATE,
                source: source.identity(),
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                scale_percent: 100,
                application_instance: Some(DesktopApplicationInstance::Launch { serial: 7 }),
                frames: 1,
            });
        update_generation_state(&mut sharing, |generation| {
            generation.portal_sessions.push(PortalSession {
                persistence: Default::default(),
                additional_approvals: Vec::new(),
                additional_captures: BTreeSet::new(),
                remote: None,
                handle: "/org/freedesktop/portal/desktop/session/1_2/share".to_owned(),
                application_id: "trusted-browser".to_owned(),
                application_instance: DesktopApplicationInstance::Launch { serial: 7 },
                selection: Some(PortalSelection {
                    multiple: false,
                    source_types: portal::SOURCE_MONITOR,
                    cursor_mode: portal::CURSOR_HIDDEN,
                }),
                start_attempted: true,
                approved: Some(PortalApproval {
                    capture,
                    source: source.clone(),
                    cursor_mode: DesktopCaptureCursorMode::Hidden,
                    scale_percent: 100,
                }),
                capture: Some(capture),
            });
        });
        reset_session();
        sharing.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut sharing);
        assert!(
            !portal_indicator_rows(&sharing).is_empty(),
            "the active share shows its indicator"
        );
        assert!(shown_text::private_input_shown(&sharing));
        assert_eq!(
            sharing.appearance.gpu_scene.effect.is_none(),
            repository,
            "repository={repository}"
        );
        assert!(
            sharing.appearance.cursor_swing.is_some(),
            "the sharing indicator leaves the pointer swinging"
        );
        forget_pointer_flair();
        pointer_flair::note_press(&sharing, sharing.pointer);
        assert_ne!(pointer_flair_counts().0, 0);

        // An exclusive portal consent prompt still pauses every theme and pointer effect.
        update_generation_state(&mut sharing, |generation| {
            generation.portal_picker = Some(PortalPicker {
                remember: Default::default(),
                additional_selected: Vec::new(),
                broker_request: 1,
                request_handle: "/org/freedesktop/portal/desktop/request/1_2/pick".to_owned(),
                application_id: "trusted-browser".to_owned(),
                application_instance: DesktopApplicationInstance::Launch { serial: 7 },
                origin: None,
                purpose: PortalPickerPurpose::Screenshot,
                allowed_types: portal::SOURCE_MONITOR,
                cursor_mode: portal::CURSOR_HIDDEN,
                first_source: 0,
                selected: None,
            });
        });
        reset_session();
        sharing.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut sharing);
        assert_eq!(sharing.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(sharing.appearance.gpu_scene.effect.is_none());
        assert!(
            sharing.appearance.cursor_swing.is_none(),
            "an exclusive portal prompt still pauses the pointer's swing"
        );
        assert_eq!(pointer_flair_counts(), (0, 0));

        // Active screen recording: both the bar readout and the recording outline.
        let mut recording = two_display_state();
        recording.pointer_cursor = PointerCursor::Default;
        let region = Rect {
            x: recording.outputs[0].x + 40,
            y: recording.outputs[0].y + 40,
            width: 320,
            height: 200,
        };
        let rec_source = DesktopCaptureSource::DesktopRegion { region };
        recording
            .captures
            .push(seeddesk_core::desktop_protocol::DesktopCapture {
                capture: 92,
                width: 320,
                height: 200,
                frames_per_second: 30,
                source: rec_source.identity(),
                cursor_mode: DesktopCaptureCursorMode::Embedded,
                scale_percent: 100,
                application_instance: None,
                frames: 1,
            });
        update_generation_state(&mut recording, |generation| {
            generation.recording = Some(Recording {
                audio_lost: Vec::new(),
                capture: 92,
                output: 0,
                path: "/tmp/recording.mp4".to_owned(),
                region: Some(region),
                source: rec_source.clone(),
                quality: RecordingQuality::Balanced,
                scale_percent: 100,
                width: 320,
                height: 200,
                frames_per_second: 30,
                microphone: None,
                system: None,
                finalizing: false,
                stop_reason: None,
            });
        });
        assert!(
            recording_outline(
                &recording,
                generation_state(&recording).recording.as_ref().unwrap(),
            )
            .is_some(),
            "the active recording draws its outline"
        );
        reset_session();
        recording.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut recording);
        assert!(shown_text::private_input_shown(&recording));
        assert_eq!(
            recording.appearance.gpu_scene.effect.is_none(),
            repository,
            "repository={repository}"
        );
        assert!(
            recording.appearance.cursor_swing.is_some(),
            "the recording outline and bar readout leave the pointer swinging"
        );
        forget_pointer_flair();
        pointer_flair::note_press(&recording, recording.pointer);
        assert_ne!(pointer_flair_counts().0, 0);
    }
}

#[test]
fn capture_retained_scene_enforces_strict_privacy_isolation() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = base_desktop_state();
    update_persistent_state(&mut state, |persistent| {
        persistent.zoom.on = true;
        persistent.zoom.percent = 200;
    });
    state.appearance.zoom_percent = Some(200);
    let subject = state.outputs[0];
    let _ = particles::sustain_every_event_for_tests(&state, subject);
    pointer_flair::note_press(&state, state.pointer);
    refresh_scene(&mut state);

    let vis_payload = visible_payload(&state);
    let cap_payload = capture_payload(&state);
    assert_eq!(vis_payload.scene_id, VISIBLE_SCENE_ID.0 as u32);
    assert_eq!(cap_payload.scene_id, CAPTURE_SCENE_ID.0 as u32);

    let vis_tree = decode_tree_from_reset(&vis_payload);
    let cap_tree = decode_tree_from_reset(&cap_payload);
    let tagged = |tree: &SceneTree| {
        tree.nodes().keys().any(|id| {
            id.0 >> 56 == u64::from(seeddesk_core::renderer_protocol::DESKTOP_DECORATION_TAG)
        })
    };
    assert!(!state.appearance.decorative_overlay.is_empty());
    assert!(state
        .appearance
        .decorative_overlay
        .elements
        .iter()
        .all(|element| !element.pointer_opaque));
    for &[start, end] in &state.appearance.gpu_scene.scene_decorations {
        assert!(state.scene[start as usize..end as usize]
            .iter()
            .all(|element| !element.pointer_opaque));
    }
    assert!(tagged(&vis_tree));
    assert!(!tagged(&cap_tree));

    assert!(
        has_shader(&vis_tree, material_shader_id(PARTICLES_MATERIAL_URI)),
        "visible scene must include particle MaterialPass"
    );
    assert!(
        !has_shader(&cap_tree, material_shader_id(PARTICLES_MATERIAL_URI)),
        "capture scene must NEVER include particles"
    );
    assert!(
        !has_shader(
            &cap_tree,
            bundle_shader_id("sci-fi", "scifi-phosphor-trail")
        ),
        "capture scene must NEVER include PingPongSim pointer trails"
    );
    assert!(
        layer_children(&cap_tree, GROUP_SCREEN_EFFECT).is_empty(),
        "capture scene must NEVER include full-screen post effects"
    );
    assert!(
        layer_children(&cap_tree, GROUP_POINTER_FLAIR).is_empty(),
        "capture scene must NEVER include pointer flair"
    );
    assert!(
        has_shader(&cap_tree, bundle_shader_id("sci-fi", "scifi-holo-grid")),
        "capture scene carries the theme's desktop surface material"
    );
    assert_eq!(
        emblem_outputs(
            &layer_children(&cap_tree, GROUP_LIVING_BACKGROUND),
            &state.outputs
        ),
        vec![0],
        "capture scene carries the theme's corner emblem"
    );
    // Magnification must apply only to visible scene root, NEVER capture root.
    let root_transform = |tree: &SceneTree| match tree.node(tree.root().unwrap()).unwrap().kind {
        NodeKind::Group { transform, .. } => transform,
        _ => panic!("root is Group"),
    };
    assert_ne!(root_transform(&vis_tree), Transform3D::IDENTITY);
    assert_eq!(
        root_transform(&cap_tree),
        Transform3D::IDENTITY,
        "capture scene must NEVER apply magnification transform"
    );

    // Credential prompt (PolicyKit): capture must omit credential controls/text and theme effects.
    let _secret = crate::polkit::hold_test_secret();
    open_administrator_prompt(&mut state);
    refresh_scene(&mut state);
    assert!(generation_state(&state).authentication.is_some());
    let mut cap_mirror = cap_tree;
    follow_payload(&mut cap_mirror, &capture_payload(&state));
    assert!(
        cap_mirror.collect_shown_text().is_empty(),
        "capture scene must omit shown text while credential prompt is active"
    );
    assert!(
        cap_mirror.collect_control_anchors().is_empty(),
        "capture scene must omit interactive anchors while credential prompt is active"
    );
    assert!(
        bundle_nodes(&cap_mirror).is_empty() && !has_material_pass(&cap_mirror),
        "capture scene must omit theme bundle nodes and materials while credential prompt is active"
    );

    // Lock screen / ScenePlane::Exclusive: capture must be completely empty
    // and visible scene must reset and strip all MaterialPass nodes.
    update_generation_state(&mut state, |generation| {
        generation.authentication = None;
        generation.lock = Some(Lock::default());
    });
    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);

    let vis_lock = visible_payload(&state);
    let cap_lock = capture_payload(&state);
    assert!(
        vis_lock.is_full_reset,
        "plane switch to Exclusive must emit a full reset"
    );
    assert!(
        cap_lock.is_full_reset,
        "capture plane switch to Exclusive must emit a full reset"
    );
    let vis_lock_tree = decode_tree_from_reset(&vis_lock);
    let cap_lock_tree = decode_tree_from_reset(&cap_lock);
    assert!(
        !has_material_pass(&vis_lock_tree),
        "Exclusive lock plane must NEVER emit MaterialPass effects/particles"
    );
    assert_eq!(
        cap_lock_tree.len(),
        1,
        "capture retained scene on lock/exclusive plane must contain only empty root group"
    );
    assert!(!cap_lock.has_active_animations);
}

#[test]
fn engine_evaluated_motion_tracks_respect_reduce_motion_and_idle_silence() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);

    // Move between real controls so the reticle springs between them.
    // Merely entering a button has no previous reticle position.
    add_second_display(&mut state);
    state.pointer = menu_button_center(&state);
    state.pointer.x += f64::from(state.outputs[0].width);
    refresh_scene(&mut state);
    let target = menu_button_center(&state);
    state.pointer = target;
    pointer_flair::note_motion(&state, target);
    pointer_flair::note_press(&state, target);
    state.focused_window = state.windows.first().map(|w| w.id);
    settle_title_sweep(&mut state);
    refresh_scene(&mut state);

    assert!(
        visible_payload(&state).has_active_animations,
        "active bursts/effects/hover transitions must set has_active_animations = true"
    );

    reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    refresh_scene(&mut state);
    let tree = decode_tree_from_reset(&visible_payload(&state));

    assert_no_second_face(&tree);
    let all_tracks: Vec<&AnimationTrack> = tree
        .nodes()
        .values()
        .flat_map(|node| node.animations.iter().map(|b| &b.track))
        .collect();
    assert!(
        all_tracks
            .iter()
            .any(|t| matches!(t, AnimationTrack::Keyframes { .. })),
        "retained scene must emit Keyframes tracks for hover/burst/sweep/reveal motion"
    );
    assert!(
        all_tracks
            .iter()
            .any(|t| matches!(t, AnimationTrack::Spring { .. })),
        "retained scene must emit SpringSpec tracks for hover/reticle/wobble motion"
    );
    assert!(
        all_tracks.iter().any(|t| matches!(
            t,
            AnimationTrack::Live {
                source: LiveSource::PointerX | LiveSource::PointerY,
                ..
            }
        )),
        "retained scene must emit LiveSource pointer bindings for pointer flair"
    );

    // Evaluating with `reduce_motion: true` snaps all finite/spring tracks
    // cleanly. (TimeSeconds bindings are also omitted when reduced_motion is
    // adopted on the session below.)
    let _reduced = adopt_shipped("sci-fi", |snapshot| {
        snapshot.preferences.reduced_motion = true;
    });
    state.appearance.gpu_scene.retained_scene = None;
    refresh_scene(&mut state);
    let reduced_payload = visible_payload(&state);
    assert!(
        !reduced_payload.has_active_animations,
        "reduce_motion must snap tracks and suppress moving flair/effects so has_active_animations == false"
    );
    let reduced_tree = decode_tree_from_reset(&reduced_payload);
    let eval = reduced_tree.evaluate(&FrameEvalContext {
        present_time_ns: 0,
        reduce_motion: true,
        ..FrameEvalContext::default()
    });
    assert!(
        !eval.has_active_animations,
        "evaluated reduced-motion scene must be strictly idle"
    );
}

#[test]
fn original_theme_and_screen_effects_off_emit_zero_material_pass_nodes() {
    {
        let _guard = adopt_theme(Theme::original(), |_| {});
        let mut state = base_desktop_state();
        update_generation_state(&mut state, |g| g.menu_output = Some(0));
        refresh_scene(&mut state);
        let vis_payload = visible_payload(&state);
        let vis = decode_tree_from_reset(&vis_payload);
        let cap = decode_tree_from_reset(&capture_payload(&state));
        assert!(
            !has_material_pass(&vis),
            "Original theme must emit zero MaterialPass nodes on visible scene"
        );
        assert!(
            !has_material_pass(&cap),
            "Original theme must emit zero MaterialPass nodes on capture scene"
        );
        assert!(!vis_payload.has_active_animations);
    }

    {
        let _guard = adopt_shipped("sci-fi", |snapshot| {
            snapshot.preferences.screen_effects = false;
        });
        let mut state = base_desktop_state();
        refresh_scene(&mut state);
        let vis = decode_tree_from_reset(&visible_payload(&state));
        assert!(
            !has_material_pass(&vis),
            "screen_effects_off must suppress all MaterialPass nodes"
        );
    }

    {
        let _guard = adopt_shipped("sci-fi", |snapshot| {
            snapshot.preferences.high_contrast = true;
        });
        let mut state = base_desktop_state();
        update_generation_state(&mut state, |g| g.menu_output = Some(0));
        refresh_scene(&mut state);
        let vis = decode_tree_from_reset(&visible_payload(&state));
        assert!(
            !has_material_pass(&vis),
            "high_contrast must suppress all MaterialPass nodes"
        );
        assert!(
            !vis.nodes()
                .values()
                .any(|n| matches!(n.kind, NodeKind::BackdropBlur { .. })),
            "high_contrast must suppress all BackdropBlur nodes"
        );
    }
}

#[test]
fn restore_emits_full_reset_and_discard_answer_rolls_back_retained_session() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);
    let DesktopResponse::Restored { state: restored } = handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    ) else {
        panic!("Restore must succeed");
    };
    let restored_payload = visible_payload(&restored);
    assert!(
        restored_payload.is_full_reset,
        "generation Restore must emit a full reset retained scene"
    );

    let mut held = Some(HeldDesktop::of(restored.clone()));
    let checkpoint_before_rev = restored_payload.revision;
    let menu_center = menu_button_center(&restored);
    let motion_req = WireRequest::Motion {
        x: menu_center.x,
        y: menu_center.y,
        previous: Default::default(),
        changes: DesktopChanges::default(),
    };
    let Completed::Request(completed) =
        complete_request(&mut held, motion_req).expect("motion completes")
    else {
        panic!("expected Completed::Request");
    };
    let response = handle_request(completed.request, &DesktopPolicy::default());
    let _wire =
        wire_response(&mut held, response, completed.answering, Vec::new()).expect("wire ok");

    let discarded =
        complete_request(&mut held, WireRequest::DiscardAnswer).expect("discard succeeds");
    assert!(matches!(discarded, Completed::Discarded));

    // A follow-up composition against the restored state must still cleanly
    // diff from the pre-discard adopted revision without error.
    let mut follow_up = restored;
    follow_up.pointer = menu_center;
    refresh_scene(&mut follow_up);
    let after = visible_payload(&follow_up);
    assert!(!after.is_full_reset);
    assert_eq!(after.revision, checkpoint_before_rev + 1);
    let mut mirror = decode_tree_from_reset(&restored_payload);
    let _ = apply_incremental(&mut mirror, &after);
}

#[test]
fn checkpoint_shares_the_session_until_a_change_and_rollback_restores_it() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);
    let first = visible_payload(&state);

    // Taking a checkpoint copies a pointer, and a composition that changes
    // nothing leaves the shared session untouched.
    let checkpoint = session_checkpoint();
    assert!(checkpoint_is_current(&checkpoint));
    refresh_scene(&mut state);
    assert!(
        checkpoint_is_current(&checkpoint),
        "an unchanged composition must not copy the retained session"
    );
    assert_eq!(visible_payload(&state).revision, first.revision);

    // A change copies the session; the checkpoint keeps the adopted one.
    let before_hover = state.clone();
    state.pointer = menu_button_center(&state);
    refresh_scene(&mut state);
    let hovered = visible_payload(&state);
    assert_eq!(hovered.revision, first.revision + 1);
    assert!(!checkpoint_is_current(&checkpoint));

    // Rolling back restores the exact pre-change session: the same change
    // composes the same revision again, as an increment from `first`.
    restore_session_checkpoint(checkpoint);
    let mut again = before_hover;
    again.pointer = menu_button_center(&again);
    refresh_scene(&mut again);
    let replayed = visible_payload(&again);
    assert!(!replayed.is_full_reset);
    assert_eq!(replayed.revision, first.revision + 1);
    let mut mirror = decode_tree_from_reset(&first);
    let _ = apply_incremental(&mut mirror, &replayed);
}

#[test]
fn unchanged_compositions_skip_rebuilding_diffing_and_encoding() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
    refresh_scene(&mut state);
    let first = visible_payload(&state);
    let first_capture = capture_payload(&state);
    let builds = static_segment_builds();

    for _ in 0..3 {
        refresh_scene(&mut state);
        let idle = visible_payload(&state);
        assert_eq!(idle.revision, first.revision);
        assert!(
            Arc::ptr_eq(&idle.delta_bytes, &first.delta_bytes),
            "an unchanged composition must keep the exact previous payload"
        );
        let idle_capture = capture_payload(&state);
        assert_eq!(idle_capture.revision, first_capture.revision);
        assert!(Arc::ptr_eq(
            &idle_capture.delta_bytes,
            &first_capture.delta_bytes
        ));
    }
    assert_eq!(
        static_segment_builds(),
        builds,
        "unchanged compositions must reuse every static segment"
    );
}

#[test]
fn motion_only_turn_emits_a_tiny_delta_without_rebuilding_static_segments() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = base_desktop_state();
    update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
    refresh_scene(&mut state);
    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    reset_and_emit(&mut state, &drawn);
    let base = visible_payload(&state);
    let mut mirror = decode_tree_from_reset(&base);
    let builds = static_segment_builds();

    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let idle = visible_payload(&state);
    assert_eq!(idle.revision, base.revision);
    assert!(Arc::ptr_eq(&idle.delta_bytes, &base.delta_bytes));

    pointer_flair::note_press(&state, state.pointer);
    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let burst = visible_payload(&state);
    assert!(!burst.is_full_reset);
    assert_eq!(burst.revision, base.revision + 1);
    assert_eq!(
        static_segment_builds(),
        builds,
        "a motion-only turn must not rebuild the static shell, background or text"
    );
    assert!(
        burst.delta_bytes.len() <= 1024,
        "motion-only delta is {} bytes",
        burst.delta_bytes.len()
    );
    assert!(
        burst.delta_bytes.len() * 20 < base.delta_bytes.len(),
        "motion-only delta ({} bytes) must be tiny beside the full scene ({} bytes)",
        burst.delta_bytes.len(),
        base.delta_bytes.len()
    );
    let before = mirror.len();
    let batch = apply_incremental(&mut mirror, &burst);
    assert!(
        batch.deltas.len() <= 6,
        "motion-only delta touches {} nodes of {before}",
        batch.deltas.len()
    );
    assert!(mirror.nodes().values().any(|node| node
        .animations
        .iter()
        .any(|binding| matches!(binding.track, AnimationTrack::Keyframes { .. }))));
}

#[test]
fn composing_a_throwaway_copy_keeps_the_next_answer_incremental() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);
    let first = visible_payload(&state);

    // A copy composed to inspect what is drawn advances the session, but the
    // broker never sees its revision.
    let mut copy = state.clone();
    copy.pointer = menu_button_center(&copy);
    refresh_scene(&mut copy);
    assert_eq!(visible_payload(&copy).revision, first.revision + 1);

    // The held state, unchanged, keeps the payload the broker holds.
    refresh_scene(&mut state);
    let kept = visible_payload(&state);
    assert_eq!(kept.revision, first.revision);
    assert!(Arc::ptr_eq(&kept.delta_bytes, &first.delta_bytes));

    // A real change diffs from the revision the held state names.
    state.pointer = menu_button_center(&state);
    refresh_scene(&mut state);
    let hovered = visible_payload(&state);
    assert!(
        !hovered.is_full_reset,
        "a throwaway composition must not force a full reset"
    );
    assert!(hovered.revision > first.revision + 1);
    let mut mirror = decode_tree_from_reset(&first);
    let _ = apply_incremental(&mut mirror, &hovered);
}

#[test]
fn adjacent_same_colour_solids_coalesce_exactly() {
    let red = [200, 0, 0, 255];
    let blue = [0, 0, 200, 255];
    let row: Vec<_> = (0..8).map(|i| test_solid(i * 4, 10, 4, 1, red)).collect();
    assert_eq!(
        coalesced_solid_count(&row),
        1,
        "a run of one row is one box"
    );
    let column: Vec<_> = (0..8).map(|i| test_solid(5, 20 + i, 30, 1, red)).collect();
    assert_eq!(
        coalesced_solid_count(&column),
        1,
        "stacked rows are one box"
    );
    assert_eq!(
        coalesced_solid_count(&[test_solid(0, 0, 4, 1, red), test_solid(5, 0, 4, 1, red)]),
        2,
        "a gap keeps the runs apart"
    );
    assert_eq!(
        coalesced_solid_count(&[test_solid(0, 0, 4, 1, red), test_solid(4, 0, 4, 1, blue)]),
        2,
        "colours never merge"
    );
    assert_eq!(
        coalesced_solid_count(&[
            test_solid(0, 0, 4, 1, red),
            test_solid(4, 0, 4, 1, blue),
            test_solid(8, 0, 4, 1, red),
        ]),
        3,
        "runs merge only with their neighbour in painting order"
    );
    assert_eq!(
        coalesced_solid_count(&[test_solid(0, 0, 4, 1, red), test_solid(4, 0, 4, 2, red)]),
        2,
        "rows of different heights do not make one rectangle"
    );
}

fn test_solid(x: i32, y: i32, width: i32, height: i32, rgba: [u8; 4]) -> SolidSceneElement {
    SolidSceneElement {
        rectangle: SceneRect::from_logical(Rect {
            x,
            y,
            width,
            height,
        }),
        rgba,
        pointer_opaque: false,
    }
}

fn test_raster(name: &str, solid_elements_before: u32, x: i32, y: i32) -> RasterSceneElement {
    RasterSceneElement {
        solid_elements_before,
        rectangle: SceneRect::from_logical(Rect {
            x,
            y,
            width: 2,
            height: 2,
        }),
        image: Arc::new(RasterImage {
            id: name.to_owned(),
            width: 2,
            height: 2,
            pixels: Arc::from(vec![255_u8; 16]),
        }),
        pointer_opaque: false,
    }
}

fn solid_bounds(solid: &SolidSceneElement) -> seeddesk_scene::RectF {
    let rect = solid.rectangle;
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    seeddesk_scene::RectF::new(
        rect.x as f32 / unit,
        rect.y as f32 / unit,
        rect.width as f32 / unit,
        rect.height as f32 / unit,
    )
}

#[test]
fn solids_and_rasters_paint_in_their_shared_order_and_a_raster_splits_a_run() {
    let red = [200, 0, 0, 255];
    let green = [0, 200, 0, 255];
    let blue = [0, 0, 200, 255];
    let grey = [90, 90, 90, 255];

    // Two touching red solids are one box, unless a raster lies between them.
    let front = test_solid(0, 0, 4, 1, red);
    let back = test_solid(4, 0, 4, 1, red);
    let pair = [front.clone(), back.clone()];
    assert_eq!(coalesced_solid_count(&pair), 1);
    // Identical paint can be reused if its role stays the same. Changing
    // just one solid into decoration splits the node without a new scene id.
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    state.scene_rasters.clear();
    state.scene = pair.to_vec();
    state.scene_id = composition_identity(&state.scene, &[]);
    reset_and_emit(&mut state, &[]);
    let mut tree = decode_tree_from_reset(&visible_payload(&state));
    assert_eq!(layer_children(&tree, GROUP_SHELL_CHROME).len(), 1);
    state.appearance.gpu_scene.scene_decorations = vec![[0, 1]];
    super::retained_scene::emit_desktop_scenes(&mut state, &[], &[], &[]);
    follow_payload(&mut tree, &visible_payload(&state));
    let split = layer_children(&tree, GROUP_SHELL_CHROME);
    assert_eq!(split.len(), 2);
    let tag = u64::from(seeddesk_core::renderer_protocol::DESKTOP_DECORATION_TAG);
    assert_ne!(split[0].id.0 >> 56, tag);
    assert_eq!(split[1].id.0 >> 56, tag);
    use seeddesk_core::desktop_protocol::{BoxFill, SceneBox, ShapedBox};
    let rim = SceneBox {
        solid_elements_before: 1,
        clip: vec![],
        value: ShapedBox {
            shape: BoxShape {
                rectangle: SceneRect::from_logical(Rect {
                    x: 1,
                    y: 2,
                    width: 8,
                    height: 9,
                }),
                corners: Default::default(),
            },
            fill: BoxFill::Solid { rgba: [0; 4] },
            border_width: 1,
            border_rgba: [255; 4],
            shadow: None,
        },
    };
    assert_eq!(
        chrome_paint_order(&pair, &[test_raster("between", 1, 2, 0)], &[rim]),
        vec![
            PaintedChrome::Solid(solid_bounds(&back)),
            PaintedChrome::Plate(seeddesk_scene::RectF::new(1., 2., 8., 9.)),
            PaintedChrome::Raster("between".to_owned()),
            PaintedChrome::Solid(solid_bounds(&front)),
        ],
        "a raster between two same-colour solids keeps them apart, in order"
    );
    // A raster in front of both or behind both leaves them one run.
    for slot in [0, 2] {
        let order = chrome_paint_order(&pair, &[test_raster("edge", slot, 2, 0)], &[]);
        assert_eq!(order.len(), 2, "slot {slot}: {order:?}");
    }

    // Front to back: a, s0, s1, b, c, s2, s3, d, e (past the end).
    let solids = [
        test_solid(0, 10, 4, 4, red),
        test_solid(10, 10, 4, 4, green),
        test_solid(20, 10, 4, 4, blue),
        test_solid(30, 10, 4, 4, grey),
    ];
    let rasters = [
        test_raster("a", 0, 0, 30),
        test_raster("b", 2, 4, 30),
        test_raster("c", 2, 8, 30),
        test_raster("d", 4, 12, 30),
        test_raster("e", 99, 16, 30),
    ];
    let raster = |name: &str| PaintedChrome::Raster(name.to_owned());
    let solid = |index: usize| PaintedChrome::Solid(solid_bounds(&solids[index]));
    let expected = vec![
        raster("e"),
        raster("d"),
        solid(3),
        solid(2),
        raster("c"),
        raster("b"),
        solid(1),
        solid(0),
        raster("a"),
    ];
    assert_eq!(chrome_paint_order(&solids, &rasters, &[]), expected);

    let mut state = base_desktop_state();
    refresh_scene(&mut state);
    state.scene = solids.to_vec();
    state.scene_rasters = rasters.to_vec();
    state.scene_id = composition_identity(&state.scene, &state.scene_rasters);
    reset_and_emit(&mut state, &[]);
    let tree = decode_tree_from_reset(&visible_payload(&state));
    let children = match &tree.node(GROUP_SHELL_CHROME).expect("chrome layer").kind {
        NodeKind::Group { children, .. } => children.clone(),
        other => panic!("chrome layer is a group, not {other:?}"),
    };
    let painted: Vec<_> = children
        .iter()
        .flat_map(|id| match &tree.node(*id).expect("child exists").kind {
            NodeKind::SolidRuns { runs, .. } => runs
                .iter()
                .map(|run| PaintedChrome::Solid(run.rect))
                .collect::<Vec<_>>(),
            NodeKind::Image { resource_id, .. } => {
                let name = rasters
                    .iter()
                    .map(|r| r.image.id.as_str())
                    .find(|name| fnv1a_64(name.as_bytes()).max(1) == resource_id.0)
                    .unwrap_or("unknown");
                vec![PaintedChrome::Raster(name.to_owned())]
            }
            other => panic!("unexpected chrome node {other:?}"),
        })
        .collect();
    assert_eq!(&painted[..expected.len()], expected.as_slice());
}

fn foreground_layer(tree: &SceneTree) -> Option<Vec<seeddesk_scene::RectF>> {
    let NodeKind::Group { children, .. } = &tree.node(GROUP_FOREGROUND)?.kind else {
        panic!("foreground layer is a group");
    };
    Some(
        children
            .iter()
            .flat_map(|id| match &tree.node(*id).expect("child exists").kind {
                NodeKind::SolidRuns { runs, .. } => runs.iter().map(|run| run.rect),
                other => panic!("unexpected foreground node {other:?}"),
            })
            .collect(),
    )
}

fn paints_solid(tree: &SceneTree, rect: seeddesk_scene::RectF) -> bool {
    tree.nodes().values().any(|node| match &node.kind {
        NodeKind::SdfBox { bounds, .. } => *bounds == rect,
        NodeKind::SolidRuns { runs, .. } => runs.iter().any(|run| run.rect == rect),
        _ => false,
    })
}

#[test]
fn foreground_art_is_a_cached_layer_of_the_ordinary_visible_scene_only() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);
    let pointer = test_solid(300, 300, 3, 9, [0, 120, 255, 255]);
    let label = test_solid(310, 300, 20, 6, [255, 255, 255, 255]);
    state.appearance.foreground = vec![pointer.clone(), label.clone()];
    fresh_emit(&mut state);

    let base = visible_payload(&state);
    let mut mirror = decode_tree_from_reset(&base);
    assert_eq!(
        foreground_layer(&mirror),
        Some(vec![solid_bounds(&label), solid_bounds(&pointer)]),
        "foreground art is its own layer, back to front"
    );
    let root_children = root_children(&mirror);
    let at = |id| root_children.iter().position(|child| *child == id);
    assert!(at(GROUP_FOREGROUND) > at(GROUP_SHELL_CONTROLS));
    assert!(at(GROUP_FOREGROUND) > at(GROUP_SHELL_CHROME));
    assert_eq!(
        root_children.last(),
        Some(&GROUP_FOREGROUND),
        "on Original nothing paints over the foreground"
    );

    // The privacy-filtered capture never carries it.
    let capture = capture_payload(&state);
    let capture_tree = decode_tree_from_reset(&capture);
    assert!(foreground_layer(&capture_tree).is_none());
    assert!(!paints_solid(&capture_tree, solid_bounds(&pointer)));

    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let builds = static_segment_builds();
    let kept = visible_payload(&state);
    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let idle = visible_payload(&state);
    assert_eq!(idle.revision, kept.revision);
    assert!(Arc::ptr_eq(&idle.delta_bytes, &kept.delta_bytes));
    assert_eq!(static_segment_builds(), builds);

    let moved = test_solid(340, 320, 3, 9, [0, 120, 255, 255]);
    state.appearance.foreground = vec![moved.clone(), label.clone()];
    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let stepped = visible_payload(&state);
    assert!(!stepped.is_full_reset);
    assert_eq!(
        static_segment_builds(),
        builds + 1,
        "only the foreground segment is rebuilt"
    );
    let batch = apply_incremental(&mut mirror, &stepped);
    assert!(
        batch.deltas.len() <= 4,
        "{} deltas for one moved span",
        batch.deltas.len()
    );
    assert_eq!(
        foreground_layer(&mirror),
        Some(vec![solid_bounds(&label), solid_bounds(&moved)])
    );
    assert_eq!(
        capture_payload(&state).revision,
        capture.revision,
        "foreground changes never touch the capture scene"
    );

    // The exclusive (lock) plane never shows it.
    lock_desktop(&mut state);
    state.appearance.foreground = vec![pointer.clone(), label];
    fresh_emit(&mut state);
    let locked = decode_tree_from_reset(&visible_payload(&state));
    assert!(foreground_layer(&locked).is_none());
    assert!(!paints_solid(&locked, solid_bounds(&pointer)));
}

#[test]
fn particle_emitters_stand_in_the_layer_group_their_particle_layer_names() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = base_desktop_state();
    let subject = state.outputs[0];
    let _ = particles::sustain_every_event_for_tests(&state, subject);
    refresh_scene(&mut state);
    let template = state
        .appearance
        .gpu_scene
        .particles
        .first()
        .cloned()
        .expect("sustained particle emitter");
    // One emitter per layer, told apart by its burst (uniform 4).
    let layers = [
        (ParticleLayer::Desktop, GROUP_PARTICLES_DESKTOP, 1_u16),
        (ParticleLayer::Windows, GROUP_PARTICLES_WINDOWS, 2),
        (ParticleLayer::Front, GROUP_PARTICLES, 3),
    ];
    let emitters: Vec<_> = layers
        .iter()
        .map(|&(layer, _, burst)| {
            let mut emitter = template.clone();
            emitter.id = 0x5eed_0000 + u64::from(burst);
            emitter.layer = layer;
            emitter.burst = burst;
            emitter
        })
        .collect();
    state.appearance.foreground = vec![test_solid(300, 300, 3, 9, [0, 120, 255, 255])];
    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    state.appearance.gpu_scene.particles = emitters;
    reset_and_emit(&mut state, &drawn);

    let base = visible_payload(&state);
    let tree = decode_tree_from_reset(&base);
    let particle_shader = material_shader_id(PARTICLES_MATERIAL_URI);
    for (layer, group, burst) in layers {
        let NodeKind::Group { children, .. } = &tree
            .node(group)
            .unwrap_or_else(|| panic!("{layer:?} particle layer group {group:?}"))
            .kind
        else {
            panic!("particle layer {group:?} is a group");
        };
        let bursts: Vec<f32> = children
            .iter()
            .map(|id| match &tree.node(*id).expect("child exists").kind {
                NodeKind::MaterialPass {
                    shader_id,
                    uniforms,
                    ..
                } if *shader_id == particle_shader => uniforms[4],
                other => panic!("unexpected particle layer node {other:?}"),
            })
            .collect();
        assert_eq!(
            bursts,
            vec![f32::from(burst)],
            "{layer:?} emitters stand only in {group:?}"
        );
    }

    let root_children = root_children(&tree);
    // Private-input marks draw nothing and come first, followed by painter's order (empty groups
    // omitted): desktop particles behind windows (15), window particles behind shell art (16), and
    // front particles behind foreground, flair, and screen effect (12).
    let painter = [17, 2, 3, 15, 4, 6, 16, 5, 7, 8, 9, 10, 12, 14, 11, 13].map(NodeId);
    let rank = |id: &NodeId| {
        painter
            .iter()
            .position(|group| group == id)
            .unwrap_or_else(|| panic!("{id:?} is a structural group"))
    };
    let mut ordered = root_children.clone();
    ordered.sort_by_key(rank);
    assert_eq!(root_children, ordered, "root layers in painter's order");
    for group in [
        GROUP_PARTICLES_DESKTOP,
        GROUP_PARTICLES_WINDOWS,
        GROUP_PARTICLES,
        GROUP_FOREGROUND,
    ] {
        assert!(
            root_children.contains(&group),
            "{group:?} in {root_children:?}"
        );
    }

    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let kept = visible_payload(&state);
    super::retained_scene::emit_desktop_scenes(&mut state, &drawn, &drawn, &[]);
    let idle = visible_payload(&state);
    assert_eq!(idle.revision, kept.revision);
    assert!(Arc::ptr_eq(&idle.delta_bytes, &kept.delta_bytes));
}

/// Both flag bits of a built-in effect's shader id (`STILL_CLOCK_BIT` and
/// `GROUND_ONLY_BIT` in `seeddesk-render`).
const STILL_BIT: u64 = 1 << 63;
const GROUND_BIT: u64 = 1 << 62;

const BUNDLE_SHADER_TAG: u64 = 0x5EB5;
const BUNDLE_RESOURCE_TAG: u64 = 0x5EBA;

fn fresh_visible(state: &mut DesktopState) -> (SceneTree, bool) {
    fresh_emit(state);
    let payload = visible_payload(state);
    (
        decode_tree_from_reset(&payload),
        payload.has_active_animations,
    )
}

fn layer_children(tree: &SceneTree, group: NodeId) -> Vec<seeddesk_scene::SceneNode> {
    let Some(node) = tree.node(group) else {
        return Vec::new();
    };
    match &node.kind {
        NodeKind::Group { children, .. } => children
            .iter()
            .map(|id| tree.node(*id).expect("listed child exists").clone())
            .collect(),
        other => panic!("layer {group:?} is a group, not {other:?}"),
    }
}

fn is_bundle_material(node: &seeddesk_scene::SceneNode) -> bool {
    matches!(node.kind, NodeKind::MaterialPass { shader_id, .. } if shader_id.0 >> 48 == BUNDLE_SHADER_TAG)
}

/// Every node a theme bundle contributes, anywhere in the tree: its
/// materials, its emblem picture, framing lines and 2.5D accents.
fn bundle_nodes(tree: &SceneTree) -> Vec<seeddesk_scene::SceneNode> {
    tree.nodes()
        .values()
        .filter(|node| {
            is_bundle_material(node)
                || matches!(node.kind, NodeKind::Image { resource_id, .. } if resource_id.0 >> 48 == BUNDLE_RESOURCE_TAG)
                || matches!(
                    node.kind,
                    NodeKind::VectorPath { .. } | NodeKind::Mesh3D { .. }
                )
        })
        .cloned()
        .collect()
}

fn bundle_material_ids(nodes: &[seeddesk_scene::SceneNode]) -> Vec<seeddesk_scene::ShaderId> {
    nodes
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::MaterialPass { shader_id, .. } if shader_id.0 >> 48 == BUNDLE_SHADER_TAG => {
                Some(shader_id)
            }
            _ => None,
        })
        .collect()
}

fn count_kind(nodes: &[seeddesk_scene::SceneNode], kind: fn(&NodeKind) -> bool) -> usize {
    nodes.iter().filter(|node| kind(&node.kind)).count()
}

fn is_image(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::Image { .. })
}

fn is_vector(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::VectorPath { .. })
}

fn is_mesh(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::Mesh3D { .. })
}

/// A desktop whose pointer rests on bare desktop near the lower-right
/// corner, over no control, so no hover transition is running: what is
/// left moving is what the theme draws.
fn idle_desktop_state() -> DesktopState {
    let mut state = base_desktop_state();
    let output = state.outputs[0];
    state.pointer = Point {
        x: f64::from(output.x + output.width - 12),
        y: f64::from(output.y + output.height - 12),
    };
    state
}

/// Whether the scene still asks for frames once every transition the shell
/// started has settled: only an endless track (the clock) keeps it drawing.
fn keeps_drawing(tree: &SceneTree, reduce_motion: bool) -> bool {
    tree.evaluate(&FrameEvalContext {
        present_time_ns: 60_000_000_000,
        reduce_motion,
        ..FrameEvalContext::default()
    })
    .has_active_animations
}

#[test]
fn bundle_ids_match_the_renderer_loader_golden_values() {
    // Golden values of `seeddesk-render`'s `derive_bundle_shader_id` and
    // `derive_bundle_resource_id`, computed independently from the same
    // SHA-256 recipe.
    for (theme, material, golden) in [
        ("paper", "paper-rag-fiber", 0x5eb5_0ad8_39eb_b145_u64),
        ("sci-fi", "scifi-holo-grid", 0x5eb5_2f4f_b453_c121),
        ("sci-fi", "scifi-phosphor-trail", 0x5eb5_6c4e_4048_e8ec),
        ("conversation-pit", "pit-warm-weave", 0x5eb5_d74c_1cb4_61f9),
        ("aurora", "glow", 0x5eb5_334d_9513_a456),
    ] {
        assert_eq!(
            bundle_shader_id(theme, material).0,
            golden,
            "{theme}/{material}"
        );
    }
    for (theme, asset, golden) in [
        ("paper", "paper-seal", 0x5eba_a62d_ff04_503a_u64),
        ("sci-fi", "scifi-reticle", 0x5eba_afbb_90bb_5201),
        ("conversation-pit", "pit-arch", 0x5eba_87da_ace4_473d),
        ("aurora", "glow", 0x5eba_c9e6_441e_fecd),
    ] {
        assert_eq!(
            bundle_resource_id(theme, asset).0,
            golden,
            "{theme}/{asset}"
        );
    }
    assert_ne!(
        bundle_shader_id("aurora", "glow"),
        bundle_shader_id("borealis", "glow")
    );

    // A built-in effect's id never carries a flag bit of its name's hash:
    // scanlines' FNV-1a hash has bit 63 set, which drew it frozen.
    let raw = fnv1a_64(b"seeddesk:screen/scanlines");
    assert_eq!(raw, 0xaaa1_7a08_8cc6_1472);
    let moving = material_shader_id("seeddesk:screen/scanlines");
    assert_eq!(moving.0, raw & !(STILL_BIT | GROUND_BIT));
    assert_eq!(moving.0 & (STILL_BIT | GROUND_BIT), 0);
    let still = still_material_shader_id("seeddesk:screen/scanlines");
    assert_eq!(still.0, moving.0 | STILL_BIT);
    // Starfield's hash has bit 62 set, which drew its ground alone.
    assert_eq!(
        material_shader_id("seeddesk:background/starfield").0 & GROUND_BIT,
        0
    );
}

#[test]
fn original_theme_emits_no_bundle_nodes_and_declares_original_hint() {
    let _guard = adopt_shipped("original", |_| {});
    let mut state = idle_desktop_state();
    let (tree, active) = fresh_visible(&mut state);
    assert!(bundle_nodes(&tree).is_empty(), "Original brings no bundle");
    assert!(layer_children(&tree, GROUP_LIVING_BACKGROUND).is_empty());
    assert!(layer_children(&tree, GROUP_SCREEN_EFFECT).is_empty());
    assert!(!active, "Original stays idle");
    let hint = state
        .appearance
        .gpu_scene
        .theme_hint
        .clone()
        .expect("every composition declares the active theme");
    assert_eq!(hint.reference, "original");
    assert_eq!(hint.commit, None);
    assert!(!hint.preview && !hint.high_contrast && !hint.reduce_motion);
    hint.validate().expect("hint validates");
}

#[test]
fn paper_bundle_draws_its_fiber_surface_and_seal_emblem_and_stays_idle() {
    let _guard = adopt_shipped("paper", |_| {});
    let mut state = idle_desktop_state();
    let (tree, _) = fresh_visible(&mut state);
    let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
    assert_eq!(
        bundle_material_ids(&desktop),
        vec![bundle_shader_id("paper", "paper-rag-fiber")]
    );
    let fiber = desktop
        .iter()
        .find(|node| is_bundle_material(node))
        .unwrap();
    match &fiber.kind {
        NodeKind::MaterialPass {
            uniforms,
            inputs,
            ping_pong_id,
            quality_cost,
            ..
        } => {
            assert_eq!(inputs, &vec![seeddesk_scene::MaterialInput::Backdrop]);
            assert_eq!(*ping_pong_id, None);
            assert_eq!(*quality_cost, 2);
            assert_eq!(uniforms[..4], [0.035, 0.026, 0.012, 0.0]);
            assert_eq!(uniforms[8..12], [0.96, 0.93, 0.86, 1.0]);
        }
        _ => unreachable!(),
    }
    assert!(fiber.animations.is_empty(), "paper's fibres never move");

    let seal = bundle_resource_id("paper", "paper-seal");
    let images: Vec<_> = desktop
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::Image {
                bounds,
                resource_id,
                tint,
                sampling,
                ..
            } => Some((bounds, resource_id, tint, sampling)),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), state.outputs.len(), "one emblem per output");
    let output = state.outputs[0];
    let (bounds, resource_id, tint, sampling) = images[0];
    assert_eq!(resource_id, seal);
    assert_eq!(tint.0[3], 0.14);
    assert_eq!(sampling, seeddesk_scene::ImageSampling::Bilinear);
    // Lower-right inset corner, clear of the top bar and the icon grid.
    assert!(bounds.x > output.x as f32 + output.width as f32 * 0.5);
    assert!(bounds.y > output.y as f32 + output.height as f32 * 0.5);
    assert!(bounds.x + bounds.width < (output.x + output.width) as f32);
    assert!(bounds.y + bounds.height < (output.y + output.height) as f32);
    assert_eq!(count_kind(&desktop, is_vector), state.outputs.len());
    assert_eq!(count_kind(&desktop, is_mesh), 0, "paper is a flat sheet");
    assert!(bundle_nodes(&tree)
        .iter()
        .all(|node| node.animations.is_empty()));
    assert!(!keeps_drawing(&tree, false), "paper stays idle");
}

/// Repository theme simulations omit live pointer bindings; the render daemon decides pointer
/// access by repository trust, which the desktop does not know.
#[test]
fn a_repository_themes_simulation_gets_no_pointer_binding() {
    let reference = "repository:demo:trail";
    let mut theme = named("sci-fi").expect("sci-fi ships");
    theme.name = reference.to_owned();
    let _guard = adopt_with_effects(theme, |_| {});
    let mut state = idle_desktop_state();
    let (tree, _) = fresh_visible(&mut state);
    let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
    let trail = bundle_shader_id(reference, "scifi-phosphor-trail");
    let simulation = desktop
        .iter()
        .find(|node| {
            matches!(
                node.kind,
                NodeKind::MaterialPass { shader_id, ping_pong_id: Some(_), .. } if shader_id == trail
            )
        })
        .expect("the repository theme's simulation is drawn");
    assert!(
        has_live_source(simulation, LiveSource::TimeSeconds),
        "the simulation still advances with the clock"
    );
    for source in [LiveSource::PointerX, LiveSource::PointerY] {
        assert!(
            !has_live_source(simulation, source),
            "no {source:?} binding on a repository theme's simulation"
        );
    }
}

#[test]
fn pointer_trails_do_not_light_the_entire_wallpaper() {
    for name in ["sci-fi", "kintsugi", "vitrail"] {
        let _guard = adopt_shipped(name, |_| {});
        let (tree, _) = fresh_visible(&mut idle_desktop_state());
        let sky = layer_children(&tree, GROUP_LIVING_BACKGROUND);
        let uniforms = sky
            .iter()
            .find_map(|node| match node.kind {
                NodeKind::MaterialPass {
                    ping_pong_id: Some(_),
                    uniforms,
                    ..
                } => Some(uniforms),
                _ => None,
            })
            .expect("the desktop carries a pointer trail");
        assert_eq!(&uniforms[..4], &[0.; 4], "{name} lights the entire screen");
        assert!(
            uniforms[6] > 0. && uniforms[11] > 0.,
            "{name} still lights the pointer"
        );
    }
}

#[test]
fn scifi_bundle_draws_grid_trail_reticle_plinth_and_masked_scanlines() {
    let _guard = adopt_shipped("sci-fi", |_| {});
    let mut state = idle_desktop_state();
    let (tree, active) = fresh_visible(&mut state);
    let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
    let grid = bundle_shader_id("sci-fi", "scifi-holo-grid");
    let trail = bundle_shader_id("sci-fi", "scifi-phosphor-trail");
    assert_eq!(bundle_material_ids(&desktop), vec![grid, trail]);
    for node in desktop.iter().filter(|node| is_bundle_material(node)) {
        let NodeKind::MaterialPass {
            shader_id,
            inputs,
            ping_pong_id,
            ..
        } = &node.kind
        else {
            unreachable!()
        };
        assert!(
            has_live_source(node, LiveSource::TimeSeconds),
            "sci-fi's grid sweeps and its trail decays"
        );
        if *shader_id == trail {
            assert_eq!(
                inputs,
                &vec![seeddesk_scene::MaterialInput::PingPong(1)],
                "the trail reads last frame's buffer"
            );
            assert_eq!(*ping_pong_id, Some(1));
            assert!(has_live_source(node, LiveSource::PointerX));
        } else {
            assert_eq!(inputs, &vec![seeddesk_scene::MaterialInput::Backdrop]);
            assert_eq!(*ping_pong_id, None);
        }
    }
    let reticle = bundle_resource_id("sci-fi", "scifi-reticle");
    assert!(desktop.iter().any(|node| matches!(
        node.kind,
        NodeKind::Image { resource_id, .. } if resource_id == reticle
    )));
    assert_eq!(count_kind(&desktop, is_vector), state.outputs.len());
    assert_eq!(count_kind(&desktop, is_mesh), state.outputs.len());
    let mesh = desktop.iter().find(|node| is_mesh(&node.kind)).unwrap();
    assert!(mesh.animations.is_empty(), "the plinth itself never moves");
    if let NodeKind::Mesh3D {
        vertices,
        indices,
        lights,
        ..
    } = &mesh.kind
    {
        assert_eq!((vertices.len(), indices.len()), (20, 30));
        assert!(lights
            .iter()
            .any(|light| matches!(light, seeddesk_scene::LightSource::Directional { .. })));
    }
    assert!(active, "sci-fi's grid keeps the desktop drawing");
    assert!(keeps_drawing(&tree, false));

    let scanlines = material_shader_id("seeddesk:screen/scanlines");
    assert_eq!(screen_shaders(&tree), vec![scanlines]);
    assert_eq!(scanlines.0 & (STILL_BIT | GROUND_BIT), 0);

    state.power.on_battery = Some(true);
    let (still_tree, _) = fresh_visible(&mut state);
    let still = screen_shaders(&still_tree);
    assert_eq!(
        still,
        vec![still_material_shader_id("seeddesk:screen/scanlines")]
    );
    assert_eq!(still[0].0 & STILL_BIT, STILL_BIT);
    assert_eq!(still[0].0 & GROUND_BIT, 0);
}

/// Moving living backgrounds pass all 16 broker parameters (time-of-day and rain in the last two
/// slots). The keep-drawing binding holds its slot still so the renderer's clock never overwrites
/// rain.
#[test]
fn a_moving_living_background_keeps_its_day_and_rain_parameters() {
    let _guard = adopt_shipped("conversation-pit", |_| {});
    let mut state = idle_desktop_state();
    let (tree, _) = fresh_visible(&mut state);
    let sent = living_background::active_material(&state)
        .expect("conversation pit lays its moving lava background");
    assert!(sent.animated);
    let lava = material_shader_id("seeddesk:background/lava");
    let mut multiple = idle_desktop_state();
    let rect = |x, y, width, height| Rect {
        x,
        y,
        width,
        height,
    };
    multiple.outputs = vec![
        rect(-1966, 127, 1966, 823),
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1920, 1080),
    ];
    crate::desktop::tests::rehome_displays(&mut multiple);
    let (split, _) = fresh_visible(&mut multiple);
    let tiles: Vec<_> = split
        .nodes()
        .values()
        .filter_map(|node| match node.kind {
            NodeKind::MaterialPass {
                shader_id, bounds, ..
            } if shader_id == lava => Some(bounds),
            _ => None,
        })
        .collect();
    assert_eq!(tiles.len(), multiple.outputs.len());
    for screen in &multiple.outputs {
        assert!(tiles.contains(&seeddesk_scene::RectF::new(
            screen.x as f32,
            screen.y as f32,
            screen.width as f32,
            screen.height as f32
        )));
    }
    let program = living_background::chosen(&state).unwrap();
    let time = std::time::Duration::from_secs(86_463);
    let stamp = program.step_at(time) * u64::from(program.step_millis) * 1_000_000;
    assert_eq!(
        program.shown_seconds(time),
        seeddesk_scene::shader_clock_seconds(stamp)
    );
    let pass = tree
        .nodes()
        .values()
        .find(|node| {
            matches!(node.kind, NodeKind::MaterialPass { shader_id, .. } if shader_id == lava)
        })
        .expect("the lava pass");
    let NodeKind::MaterialPass { uniforms, .. } = &pass.kind else {
        unreachable!()
    };
    assert_eq!(
        uniforms, &sent.uniforms,
        "every parameter as the broker sent it"
    );
    // Evaluated at any time, after days of uptime too, the pass draws with
    // those parameters, and the scene keeps drawing.
    for present_time_ns in [60_000_000_000, 6 * 86_400 * 1_000_000_000 + 1_234_567] {
        let evaluated = tree.evaluate(&FrameEvalContext {
            present_time_ns,
            ..FrameEvalContext::default()
        });
        assert!(evaluated.has_active_animations);
        let drawn = evaluated
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                NodeKind::MaterialPass {
                    shader_id,
                    uniforms,
                    ..
                } if *shader_id == lava => Some(*uniforms),
                _ => None,
            })
            .expect("the lava pass is drawn");
        assert_eq!(drawn, sent.uniforms, "at {present_time_ns} ns");
    }
    assert!(keeps_drawing(&tree, false));
}

#[test]
fn conversation_pit_bundle_draws_weave_arch_and_plinth_and_stays_idle() {
    let _guard = adopt_shipped("conversation-pit", |_| {});
    let mut state = idle_desktop_state();
    let (tree, _) = fresh_visible(&mut state);
    let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
    assert_eq!(
        bundle_material_ids(&desktop),
        vec![bundle_shader_id("conversation-pit", "pit-warm-weave")]
    );
    let weave = desktop
        .iter()
        .find(|node| is_bundle_material(node))
        .unwrap();
    if let NodeKind::MaterialPass { uniforms, .. } = weave.kind {
        assert_eq!(uniforms[12..], [0.93, 0.87, 0.78, 1.0]);
    }
    let arch = bundle_resource_id("conversation-pit", "pit-arch");
    assert!(desktop.iter().any(|node| matches!(
        node.kind,
        NodeKind::Image { resource_id, .. } if resource_id == arch
    )));
    assert_eq!(count_kind(&desktop, is_vector), state.outputs.len());
    assert_eq!(count_kind(&desktop, is_mesh), state.outputs.len());
    let mesh = desktop.iter().find(|node| is_mesh(&node.kind)).unwrap();
    if let NodeKind::Mesh3D { lights, .. } = &mesh.kind {
        assert!(
            lights
                .iter()
                .all(|light| matches!(light, seeddesk_scene::LightSource::Directional { .. })),
            "the pit's plinth is lit by a fixed lamp alone"
        );
    }
    assert!(bundle_nodes(&tree)
        .iter()
        .all(|node| node.animations.is_empty()));
    // The bundle adds no motion: the only pass that keeps the desktop
    // drawing is the theme's own moving lava background, which it lays
    // whether or not it brings a bundle.
    let lava = material_shader_id("seeddesk:background/lava");
    let endless: Vec<_> = tree
        .nodes()
        .values()
        .filter(|node| has_live_source(node, LiveSource::TimeSeconds))
        .map(|node| match node.kind {
            NodeKind::MaterialPass { shader_id, .. } => Some(shader_id),
            _ => None,
        })
        .collect();
    assert_eq!(endless, vec![Some(lava)], "only the lava background moves");
}

#[test]
fn bundle_desktop_layer_reaches_capture_and_never_high_contrast_effects_off_or_lock() {
    for (name, surface_material, ping_pong_material, has_plinth) in [
        ("paper", "paper-rag-fiber", None, false),
        (
            "sci-fi",
            "scifi-holo-grid",
            Some("scifi-phosphor-trail"),
            true,
        ),
        ("conversation-pit", "pit-warm-weave", None, true),
        (
            "kintsugi",
            "kintsugi-lacquer-gold",
            Some("kintsugi-gold-ripple"),
            true,
        ),
        (
            "vitrail",
            "vitrail-leaded-prism",
            Some("vitrail-caustic-trail"),
            true,
        ),
    ] {
        {
            let _guard = adopt_shipped(name, |snapshot| {
                snapshot.preferences.high_contrast = true;
            });
            let mut state = idle_desktop_state();
            let (tree, _) = fresh_visible(&mut state);
            let capture = decode_tree_from_reset(&capture_payload(&state));
            assert!(
                bundle_nodes(&tree).is_empty(),
                "{name} visible under high contrast"
            );
            assert!(
                bundle_nodes(&capture).is_empty(),
                "{name} capture under high contrast"
            );
        }
        {
            let _guard = adopt_shipped(name, |snapshot| {
                snapshot.preferences.screen_effects = false;
            });
            let mut state = idle_desktop_state();
            let (tree, _) = fresh_visible(&mut state);
            let capture = decode_tree_from_reset(&capture_payload(&state));
            assert!(
                bundle_nodes(&tree).is_empty(),
                "{name} visible with effects off"
            );
            assert!(
                bundle_nodes(&capture).is_empty(),
                "{name} capture with effects off"
            );
        }
        {
            let _guard = adopt_with_screen_post(name, visual::Background::BuiltIn);
            let mut state = idle_desktop_state();
            fresh_emit(&mut state);
            let visible = decode_tree_from_reset(&visible_payload(&state));
            let capture = decode_tree_from_reset(&capture_payload(&state));
            let cap_desktop = layer_children(&capture, GROUP_LIVING_BACKGROUND);
            let cap_materials = bundle_material_ids(&cap_desktop);
            assert!(
                !bundle_nodes(&visible).is_empty(),
                "{name} decorates the ordinary visible desktop"
            );
            assert!(
                cap_materials.contains(&bundle_shader_id(name, surface_material)),
                "{name} capture includes desktop surface material {surface_material}"
            );
            if let Some(sim) = ping_pong_material {
                assert!(
                    !cap_materials.contains(&bundle_shader_id(name, sim)),
                    "{name} capture omits PingPongSim {sim}"
                );
            }
            assert_eq!(
                emblem_outputs(&cap_desktop, &state.outputs),
                vec![0],
                "{name} capture includes corner emblem"
            );
            assert_eq!(
                count_kind(&cap_desktop, is_vector),
                1,
                "{name} capture includes emblem frame"
            );
            assert_eq!(
                count_kind(&cap_desktop, is_mesh),
                usize::from(has_plinth),
                "{name} capture plinth matches theme"
            );
            assert!(
                layer_children(&capture, GROUP_SCREEN_EFFECT).is_empty(),
                "{name} capture omits ScreenPost"
            );

            lock_desktop(&mut state);
            let (locked, _) = fresh_visible(&mut state);
            let locked_capture = decode_tree_from_reset(&capture_payload(&state));
            assert!(
                bundle_nodes(&locked).is_empty(),
                "{name} visible on the lock screen"
            );
            assert!(
                bundle_nodes(&locked_capture).is_empty(),
                "{name} capture on the lock screen"
            );
            assert!(
                !keeps_drawing(&locked, false),
                "{name} lock screen stays idle"
            );
        }
    }
}

fn adopt_with_screen_post(name: &str, background: visual::Background) -> AppearanceGuard {
    use seeddesk_ui::appearance::theme::{BundleMaterial, BundleMaterialRole};
    let mut theme = named(name).expect("theme ships");
    theme
        .bundle
        .as_mut()
        .expect("the theme brings a bundle")
        .materials
        .push(BundleMaterial {
            id: "test-post".into(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: "materials/test-post.wgsl".into(),
            sha256: "0".repeat(64),
            ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion: true,
        });
    adopt_with_effects(theme, |snapshot| {
        snapshot.preferences.apply_to_all(background);
    })
}

fn emblem_outputs(desktop: &[seeddesk_scene::SceneNode], outputs: &[Rect]) -> Vec<usize> {
    let mut on = desktop
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::Image {
                bounds,
                resource_id,
                ..
            } if resource_id.0 >> 48 == BUNDLE_RESOURCE_TAG => outputs.iter().position(|output| {
                bounds.x >= output.x as f32 && bounds.x < (output.x + output.width) as f32
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    on.sort_unstable();
    on
}

#[test]
fn a_chosen_background_hides_the_bundles_desktop_layer_but_keeps_its_screen_post() {
    let solid = visual::Background::Solid { rgb: [9, 10, 11] };
    let picture = visual::Background::Image {
        asset: "0123456789abcdef0123456789abcdef".into(),
        placement: visual::Placement::Fill,
        position: [500; 2],
        backing: [0; 3],
    };
    for name in ["paper", "sci-fi"] {
        let post = bundle_shader_id(name, "test-post");
        let screen_post = |tree: &SceneTree| {
            bundle_material_ids(&layer_children(tree, GROUP_SCREEN_EFFECT)).contains(&post)
        };
        {
            let _guard = adopt_with_screen_post(name, visual::Background::BuiltIn);
            let mut state = idle_desktop_state();
            assert!(super::living_background::shows_built_in(&state));
            let (tree, _) = fresh_visible(&mut state);
            let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
            assert!(!bundle_material_ids(&desktop).is_empty(), "{name} built in");
            assert_eq!(emblem_outputs(&desktop, &state.outputs), vec![0], "{name}");
            assert_eq!(count_kind(&desktop, is_vector), 1, "{name} frame");
            // The emblem samples the whole rasterized picture, whatever size
            // the renderer rasterized it at.
            for node in &desktop {
                if let NodeKind::Image { source_rect, .. } = node.kind {
                    assert_eq!((source_rect.width, source_rect.height), (0.0, 0.0));
                }
            }
            assert!(screen_post(&tree), "{name} built in screen post");
        }
        for (described, chosen) in [("colour", solid.clone()), ("picture", picture.clone())] {
            let _guard = adopt_with_screen_post(name, chosen);
            let mut state = idle_desktop_state();
            assert!(!super::living_background::shows_built_in(&state));
            let (tree, _) = fresh_visible(&mut state);
            let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
            assert!(
                desktop.is_empty(),
                "{name} under a chosen {described} draws nothing hidden: {desktop:?}"
            );
            assert!(
                screen_post(&tree),
                "{name} keeps its screen post under a chosen {described}"
            );
        }

        // Two displays, the second with a chosen colour: the materials stay
        // for the first, and only the first carries the corner accents.
        let _guard = adopt_with_screen_post(name, visual::Background::BuiltIn);
        let mut state = idle_desktop_state();
        add_second_display(&mut state);
        let mut snapshot = visual::current();
        snapshot
            .preferences
            .outputs
            .insert("card0-DP-2".into(), solid.clone());
        visual::adopt(snapshot);
        reset_session();
        assert!(super::living_background::shows_built_in(&state));
        assert!(super::living_background::output_shows_built_in(&state, 0));
        assert!(!super::living_background::output_shows_built_in(&state, 1));
        let (tree, _) = fresh_visible(&mut state);
        let desktop = layer_children(&tree, GROUP_LIVING_BACKGROUND);
        assert!(!bundle_material_ids(&desktop).is_empty(), "{name} mixed");
        assert_eq!(emblem_outputs(&desktop, &state.outputs), vec![0], "{name}");
        assert_eq!(count_kind(&desktop, is_vector), 1, "{name} mixed frame");
        assert!(screen_post(&tree), "{name} mixed screen post");
    }
}

#[test]
fn reduce_motion_keeps_still_surfaces_drops_moving_bundle_materials_and_goes_idle() {
    for (name, kept) in [
        ("paper", vec![bundle_shader_id("paper", "paper-rag-fiber")]),
        ("sci-fi", vec![]),
        (
            "conversation-pit",
            vec![bundle_shader_id("conversation-pit", "pit-warm-weave")],
        ),
    ] {
        let _guard = adopt_shipped(name, |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let mut state = idle_desktop_state();
        let (tree, active) = fresh_visible(&mut state);
        let nodes = bundle_nodes(&tree);
        assert_eq!(bundle_material_ids(&nodes), kept, "{name}");
        assert!(
            nodes.iter().all(|node| node.animations.is_empty()),
            "{name}: nothing of the bundle moves under Reduce motion"
        );
        for node in &nodes {
            if let NodeKind::Mesh3D { lights, .. } = &node.kind {
                assert!(lights
                    .iter()
                    .all(|light| matches!(light, seeddesk_scene::LightSource::Directional { .. })));
            }
        }
        assert!(
            count_kind(&nodes, is_image) > 0,
            "{name} keeps its still emblem"
        );
        assert!(!active, "{name} is idle under Reduce motion");
        assert!(!keeps_drawing(&tree, true));
        let hint = state.appearance.gpu_scene.theme_hint.clone().unwrap();
        assert_eq!(hint.reference, name);
        assert!(hint.reduce_motion);
    }
}

#[test]
fn theme_hint_tracks_accessibility_overrides_even_when_nodes_are_unchanged() {
    let _guard = adopt_shipped("original", |_| {});
    let mut state = idle_desktop_state();
    refresh_scene(&mut state);
    let first = visible_payload(&state);
    assert_eq!(
        state
            .appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .map(|hint| hint.reduce_motion),
        Some(false)
    );

    // Reduce motion draws Original's idle desktop exactly as before, so the
    // composition keeps its payload: the hint must change all the same.
    let mut snapshot = visual::current();
    snapshot.preferences.reduced_motion = true;
    visual::adopt(snapshot);
    refresh_scene(&mut state);
    assert_eq!(visible_payload(&state).revision, first.revision);
    let hint = state.appearance.gpu_scene.theme_hint.clone().unwrap();
    assert!(hint.reduce_motion && !hint.high_contrast);

    let mut snapshot = visual::current();
    snapshot.preferences.high_contrast = true;
    visual::adopt(snapshot);
    refresh_scene(&mut state);
    let hint = state.appearance.gpu_scene.theme_hint.clone().unwrap();
    assert!(hint.reduce_motion && hint.high_contrast);

    // A migrated state starts from the hint the desktop last declared.
    assert_eq!(
        super::manifest::desktop_appearance(&state)
            .gpu_scene
            .theme_hint,
        Some(hint)
    );
}

struct AvailableGuard(Arc<seeddesk_ui::appearance::theme::repository::AvailableThemes>);

impl Drop for AvailableGuard {
    fn drop(&mut self) {
        seeddesk_ui::appearance::theme::repository::adopt_available(Arc::clone(&self.0));
    }
}

#[test]
fn theme_hint_names_repository_commit_and_falls_back_to_original() {
    use seeddesk_ui::appearance::theme::repository::{self, AvailableTheme, AvailableThemes};
    let _available = AvailableGuard(repository::available());
    let reference = "repository:demo:aurora";
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let mut theme = named("sci-fi").expect("sci-fi ships");
    theme.name = reference.to_owned();
    theme.bundle = None;
    let mut themes = (*repository::available()).clone();
    themes.themes.push(AvailableTheme {
        reference: reference.to_owned(),
        repository: Some("demo".to_owned()),
        commit: Some(commit.to_owned()),
        preview_owner: Some("a".repeat(32)),
        request: None,
        theme: Arc::new(theme.clone()),
    });
    repository::adopt_available(Arc::new(AvailableThemes {
        themes: themes.themes,
    }));
    let _guard = adopt_with_effects(theme, |_| {});
    let mut state = idle_desktop_state();
    fresh_emit(&mut state);
    let hint = state.appearance.gpu_scene.theme_hint.clone().unwrap();
    assert_eq!(hint.reference, reference);
    assert_eq!(hint.commit.as_deref(), Some(commit));
    assert!(hint.preview);
    hint.validate().expect("repository hint validates");

    // The catalogue no longer lists it: the hint names Original, which
    // brings no bundle, rather than a reference without its commit.
    repository::adopt_available(Arc::new(AvailableThemes::default()));
    fresh_emit(&mut state);
    let hint = state.appearance.gpu_scene.theme_hint.clone().unwrap();
    assert_eq!(hint.reference, "original");
    assert_eq!(hint.commit, None);
    assert!(!hint.preview);
    hint.validate().expect("fallback hint validates");
}

#[test]
fn multi_layer_screen_effect_draws_one_material_per_layer() {
    use seeddesk_ui::appearance::effect;
    let theme = effect::gallery_theme("effect-layers").expect("gallery theme of every layer");
    let layers = theme.effect.clone().expect("the gallery theme lays layers");
    assert!(layers.len() > 1);
    let _guard = adopt_with_effects(theme, |_| {});
    let mut state = idle_desktop_state();
    let (tree, _) = fresh_visible(&mut state);
    let screen = layer_children(&tree, GROUP_SCREEN_EFFECT);
    let composite = material_shader_id("seeddesk:screen/composite");
    let expected: Vec<_> = layers
        .iter()
        .filter_map(|layer| {
            let program = effect::program(std::slice::from_ref(layer), false)
                .ok()
                .flatten()?;
            Some((
                material_shader_id(&format!("seeddesk:screen/{}", layer.name)),
                program
                    .parameters
                    .map(|value| value as f32 / effect::FIXED_POINT),
            ))
        })
        .collect();
    assert_eq!(expected.len(), layers.len());
    let drawn: Vec<_> = screen
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::MaterialPass {
                shader_id,
                mut uniforms,
                ..
            } => {
                // Live bindings write the clock and pointer slots.
                for binding in &node.animations {
                    if let seeddesk_scene::AnimatableProperty::Uniform(slot) = binding.property {
                        uniforms[usize::from(slot)] = 0.0;
                    }
                }
                Some((shader_id, uniforms, node.id))
            }
            _ => None,
        })
        .collect();
    assert_eq!(drawn.len(), layers.len(), "one pass for every layer");
    let mut ids: Vec<_> = drawn.iter().map(|(_, _, id)| *id).collect();
    ids.dedup();
    assert_eq!(ids.len(), drawn.len(), "every layer's pass has its own id");
    for ((shader, uniforms, _), (want_shader, want_uniforms)) in drawn.iter().zip(&expected) {
        assert_ne!(*shader, composite);
        assert_eq!(shader, want_shader);
        assert_eq!(shader.0 & (STILL_BIT | GROUND_BIT), 0);
        for (got, want) in uniforms.iter().zip(want_uniforms) {
            assert!(*got == 0.0 || got == want, "{got} != {want}");
        }
    }
}

fn two_display_state() -> DesktopState {
    let mut state = base_desktop_state();
    add_second_display(&mut state);
    state
}

pub(super) fn assert_protected_plate(state: &mut DesktopState, plate: Rect, in_capture: bool) {
    reset_session();
    refresh_scene(state);
    let marked = |tree: SceneTree| {
        tree.collect_control_anchors().iter().any(|anchor| {
            anchor.role == seeddesk_scene::DIALOG_CONTROL_ROLE && anchor.bounds == rect_f(plate)
        })
    };
    assert!(marked(decode_tree_from_reset(&visible_payload(state))));
    assert_eq!(
        marked(decode_tree_from_reset(&capture_payload(state))),
        in_capture
    );
}

fn dialog_anchors(
    state: &mut DesktopState,
    scene_drawn: &[shown_text::Drawn],
) -> Vec<seeddesk_scene::RectF> {
    control_anchors(state, scene_drawn, seeddesk_scene::DIALOG_CONTROL_ROLE)
}

fn control_anchors(
    state: &mut DesktopState,
    scene_drawn: &[shown_text::Drawn],
    anchor_role: &str,
) -> Vec<seeddesk_scene::RectF> {
    reset_and_emit(state, scene_drawn);
    let tree = decode_tree_from_reset(&visible_payload(state));
    tree.nodes()
        .values()
        .filter_map(|node| match &node.kind {
            NodeKind::ControlAnchorNode { role, bounds, .. } if role == anchor_role => {
                Some(*bounds)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn every_dialog_seeddesk_shows_is_anchored_where_its_plate_stands() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = two_display_state();
    refresh_scene(&mut state);
    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    assert_eq!(dialog_anchors(&mut state, &drawn), []);

    update_generation_state(&mut state, |generation| {
        generation.shutdown = Some(shutdown_confirmation(1));
    });
    refresh_scene(&mut state);
    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    let anchors = dialog_anchors(&mut state, &drawn);
    assert_eq!(anchors.len(), 1, "{anchors:?}");
    let output = state.outputs[1];
    let plate = anchors[0];
    assert!(
        plate.x >= output.x as f32
            && plate.y >= output.y as f32
            && plate.x + plate.width <= (output.x + output.width) as f32
            && plate.y + plate.height <= (output.y + output.height) as f32,
        "{plate:?} stands on {output:?}"
    );
}

#[test]
fn the_onscreen_keyboard_is_anchored_where_its_panel_stands_while_it_shows() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = two_display_state();
    let anchors = |state: &mut DesktopState| {
        refresh_scene(state);
        let drawn = compose_scene(state, None, SceneDetail::IMAGES).drawn;
        control_anchors(
            state,
            &drawn,
            seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
        )
    };
    assert_eq!(anchors(&mut state), []);
    update_generation_state(&mut state, |generation| {
        generation.onscreen_keyboard_visible = true;
    });
    let shown = anchors(&mut state);
    let panel = super::scene_keyboard::drawn_keyboard_panel(&state).expect("a panel");
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(
        [shown[0].x, shown[0].y, shown[0].width, shown[0].height],
        [panel.x, panel.y, panel.width, panel.height].map(|edge| edge as f32)
    );
    update_generation_state(&mut state, |generation| {
        generation.onscreen_keyboard_visible = false;
    });
    assert_eq!(anchors(&mut state), []);
}

#[test]
fn every_segment_has_an_id_space_of_its_own() {
    use super::retained_scene::{mix_tagged_id, SEGMENT_COUNT};
    let of = |segment| mix_tagged_id(0x29, segment, u64::MAX, u32::MAX);
    let spaces: std::collections::BTreeSet<u64> = (0..SEGMENT_COUNT)
        .map(|segment| of(segment) >> 51)
        .collect();
    assert_eq!(spaces.len(), SEGMENT_COUNT);
    assert!((0..SEGMENT_COUNT).all(|segment| of(segment) >> 56 == 0x29));
}

/// Whatever else a scene holds, also more than it may, its marks of where a
/// person types or answers are in it.
#[test]
fn no_scene_is_too_full_for_the_marks_of_private_input() {
    use seeddesk_core::desktop_protocol::{BoxFill, BoxShadow, BoxShape, SceneBox, ShapedBox};
    let _guard = adopt_theme(Theme::original(), |_| {});
    for role in [
        seeddesk_scene::ONSCREEN_KEYBOARD_CONTROL_ROLE,
        seeddesk_scene::DIALOG_CONTROL_ROLE,
    ] {
        let mut state = two_display_state();
        // A dialog puts the keyboard away, so each stands on its own.
        update_generation_state(&mut state, |generation| {
            if role == seeddesk_scene::DIALOG_CONTROL_ROLE {
                generation.shutdown = Some(shutdown_confirmation(1));
            } else {
                generation.onscreen_keyboard_visible = true;
            }
        });
        refresh_scene(&mut state);
        let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
        let shaped = |index: i32, detailed: bool| ShapedBox {
            shape: BoxShape {
                rectangle: SceneRect::from_logical(Rect {
                    x: index % 1000,
                    y: index / 1000,
                    width: 4,
                    height: 4,
                }),
                corners: Default::default(),
            },
            fill: if detailed {
                BoxFill::Linear {
                    start: [0, 0],
                    end: [1024, 1024],
                    colors: [[1, 2, 3, 255], [4, 5, 6, 255]],
                }
            } else {
                BoxFill::Solid {
                    rgba: [1, 2, 3, 255],
                }
            },
            border_width: 0,
            border_rgba: [0; 4],
            shadow: detailed.then_some(BoxShadow {
                rgba: [0, 0, 0, 255],
                blur_radius: 8,
                offset: [1, 1],
            }),
        };
        let mut encodings = Vec::new();
        for (fill, detailed) in [(20_000, false), (20_000, true), (4_000, false)] {
            let boxes: Vec<ShapedBox> = (0..fill).map(|index| shaped(index, detailed)).collect();
            let primitives: Vec<ScenePrimitive> =
                boxes.iter().cloned().map(ScenePrimitive::Box).collect();
            let gpu = &mut state.appearance.gpu_scene;
            gpu.background = primitives.clone();
            gpu.scene = primitives;
            // Each clipped twice over, so it takes groups of its own.
            gpu.scene_boxes = boxes
                .into_iter()
                .map(|value| SceneBox {
                    solid_elements_before: 0,
                    clip: vec![value.shape.rectangle],
                    value,
                })
                .collect();
            state.appearance.foreground = (0..fill)
                .map(|index| {
                    test_solid(
                        index % 900,
                        index / 900,
                        1,
                        1,
                        [9, 9, (index % 251) as u8, 255],
                    )
                })
                .collect();
            let marks = control_anchors(&mut state, &drawn, role);
            assert_eq!(marks.len(), 1, "{role} {fill} {detailed}");
            let payload = state.appearance.gpu_scene.retained_scene.as_ref().unwrap();
            encodings.push(decode_tree_from_reset(payload).nodes().len());
        }
        // One of them was full to the last node, and one too large to be sent at
        // all, so its marks are all there is.
        let full = SceneBudget::default().max_nodes - 40;
        assert!(encodings.iter().any(|nodes| *nodes > full), "{encodings:?}");
        assert!(encodings.iter().any(|nodes| *nodes < 10), "{encodings:?}");
    }
}

#[test]
fn a_dialog_nobody_listed_is_anchored_because_the_shared_skin_drew_it() {
    let _guard = adopt_theme(Theme::original(), |_| {});
    let mut state = two_display_state();
    // A dialog no code names anywhere: drawn through the one skin every
    // dialog plate goes through, on the second display.
    let output = state.outputs[1];
    let plate = Rect {
        x: output.x + 100,
        y: output.y + 80,
        width: 320,
        height: 160,
    };
    let mut elements = Vec::new();
    let ((), drawn) = shown_text::recording(|| {
        seeddesk_ui::appearance::skin::dialog(
            &mut super::scene_painter::ScenePainter::solids(
                &mut elements,
                OutputGrid::of(&state, 1),
            ),
            &super::scene_skins::shell_theme(),
            super::scene_skins::area(plate),
            &super::scene_skins::panel_look(),
        );
    });
    assert!(!elements.is_empty(), "the plate was drawn");
    assert_eq!(dialog_anchors(&mut state, &drawn), [rect_f(plate)]);
}

#[test]
fn kohaku_pointer_trail_updates_only_pointer_flair_and_keeps_chrome_cached() {
    let _guard = adopt_shipped("kohaku", |_| {});
    let mut state = base_desktop_state();
    state.pointer = Point { x: 420.0, y: 300.0 };
    refresh_scene(&mut state);
    let drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
    reset_and_emit(&mut state, &drawn);

    let baseline_scene_id = state.scene_id;
    let baseline_boxes = state.appearance.gpu_scene.scene_boxes.clone();
    let baseline_rasters = state.scene_rasters.clone();
    let builds = static_segment_builds();

    let mut trail_seen = false;
    for step in 1..=6 {
        state.pointer = Point {
            x: 420.0 + f64::from(step) * 32.0,
            y: 300.0 + f64::from(step) * 14.0,
        };
        pointer_flair::note_motion(&state, state.pointer);
        refresh_scene(&mut state);
        let next_drawn = compose_scene(&state, None, SceneDetail::IMAGES).drawn;
        super::retained_scene::emit_desktop_scenes(&mut state, &next_drawn, &next_drawn, &[]);
        assert_eq!(
            state.scene_id, baseline_scene_id,
            "pointer trail must not mutate shell chrome scene_id (step {step})"
        );
        assert_eq!(
            state.appearance.gpu_scene.scene_boxes, baseline_boxes,
            "pointer trail must not shift scene_boxes insertion indices (step {step})"
        );
        assert_eq!(
            state.scene_rasters, baseline_rasters,
            "pointer trail must not shift scene_rasters insertion indices (step {step})"
        );
        assert_eq!(
            static_segment_builds(),
            builds,
            "pointer trail must not rebuild static chrome/background segments (step {step})"
        );
        if !state.appearance.decorative_overlay.is_empty() {
            trail_seen = true;
            assert!(state
                .appearance
                .decorative_overlay
                .elements
                .iter()
                .all(|e| !e.pointer_opaque));
        }
    }
    assert!(
        trail_seen,
        "kohaku ink trail should emit decorative_overlay elements"
    );
}

#[test]
fn occluded_afterglow_title_bar_boxes_stay_clipped_out_of_covering_window() {
    let _guard = adopt_theme(named("afterglow").expect("afterglow theme"), |snapshot| {
        snapshot.preferences.reduced_motion = true;
    });
    let mut state = base_desktop_state();
    state.windows.truncate(2);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].rectangle = Rect {
        x: 60,
        y: 100,
        width: 440,
        height: 320,
    };
    state.windows[1].decoration = WindowDecoration::Client;
    state.windows[1].rectangle = Rect {
        x: 200,
        y: 100,
        width: 520,
        height: 420,
    };
    state.focused_window = Some(state.windows[1].id);

    // Scenario A: the foreground client-decorated window sits at the same Y and
    // covers the right portion of the background window's title bar. Afterglow's
    // window shadow extends above the foreground window across the full width,
    // yielding multiple disjoint clip pieces whose bounding box would otherwise
    // paint right over the covering window's header.
    refresh_scene(&mut state);
    let bar = window_title_bar(&state.windows[0]).expect("background window has a title bar");
    let bar_scene = SceneRect::from_logical(bar);
    let bar_f = rect_f(bar);
    let content_f = rect_f(
        state.windows[0]
            .presentation
            .frame
            .inset(state.windows[0].rectangle),
    );
    let cover_a = rect_f(state.windows[1].rectangle);
    assert!(
        state
            .appearance
            .gpu_scene
            .scene_boxes
            .iter()
            .any(|placed| placed.value.shape.rectangle == bar_scene && placed.clip.len() >= 2),
        "afterglow title bar with side overlap emits a multi-rect clipped SceneBox"
    );

    let mut tree = decode_tree_from_reset(&visible_payload(&state));
    let evaluated = tree.evaluate(&FrameEvalContext::default());
    let bar_nodes: Vec<_> = evaluated
        .nodes
        .iter()
        .filter(|node| matches!(node.kind, NodeKind::SdfBox { bounds, .. } if bounds == bar_f))
        .collect();
    assert!(
        bar_nodes.len() >= 2,
        "clipped title bar emits per-span SdfBox instances"
    );
    let mut shadowed_clips = Vec::new();
    for node in &bar_nodes {
        let clip = node
            .clip
            .expect("occluded title bar SdfBox must remain clipped");
        assert!(
            clip.intersect(cover_a).is_none(),
            "title bar clip {clip:?} must not bleed into covering window {cover_a:?}"
        );
        assert!(
            clip.intersect(content_f).is_none(),
            "title bar clip {clip:?} must not bleed into own window content {content_f:?}"
        );
        if matches!(
            node.kind,
            NodeKind::SdfBox {
                shadow: Some(_),
                ..
            }
        ) {
            shadowed_clips.push(clip);
        }
    }
    assert!(
        shadowed_clips.len() >= 2,
        "shadowed title plate splits into multiple disjoint clip pieces"
    );
    for (i, a) in shadowed_clips.iter().enumerate() {
        for b in &shadowed_clips[i + 1..] {
            assert!(
                a.intersect(*b).is_none(),
                "disjoint clip pieces must never overlap: {a:?} vs {b:?}"
            );
        }
    }

    // Scenario B: move the foreground window across the middle of the title bar
    // (updating incrementally) so both ends remain visible and both the plate
    // and perimeter border split across the gap.
    state.windows[1].rectangle = Rect {
        x: 200,
        y: 80,
        width: 160,
        height: 420,
    };
    let cover_b = rect_f(state.windows[1].rectangle);
    refresh_scene(&mut state);
    follow_payload(&mut tree, &visible_payload(&state));
    let evaluated = tree.evaluate(&FrameEvalContext::default());
    let mut shadowed = Vec::new();
    let mut unshadowed = Vec::new();
    for node in &evaluated.nodes {
        let NodeKind::SdfBox { bounds, shadow, .. } = node.kind else {
            continue;
        };
        if bounds != bar_f {
            continue;
        }
        let clip = node
            .clip
            .expect("middle-occluded title bar SdfBox must remain clipped");
        assert!(
            clip.intersect(cover_b).is_none(),
            "middle-occluded clip {clip:?} must not intersect covering window {cover_b:?}"
        );
        assert!(
            clip.intersect(content_f).is_none(),
            "middle-occluded clip {clip:?} must not intersect own content {content_f:?}"
        );
        if shadow.is_some() {
            shadowed.push(clip);
        } else {
            unshadowed.push(clip);
        }
    }
    assert!(
        shadowed.len() >= 2 && unshadowed.len() >= 2,
        "both title bar plate ({}) and perimeter border ({}) split across the covering window",
        shadowed.len(),
        unshadowed.len()
    );
    assert!(
        unshadowed.iter().any(|c| c.right() <= cover_b.x)
            && unshadowed.iter().any(|c| c.x >= cover_b.right()),
        "both visible ends of the split title bar border remain clipped to their sides: {unshadowed:?}"
    );

    // Scenario C: completely covering the background title bar removes its boxes.
    state.windows[1].rectangle = Rect {
        x: 40,
        y: 80,
        width: 500,
        height: 420,
    };
    refresh_scene(&mut state);
    follow_payload(&mut tree, &visible_payload(&state));
    let evaluated = tree.evaluate(&FrameEvalContext::default());
    assert!(
        !evaluated
            .nodes
            .iter()
            .any(|node| matches!(node.kind, NodeKind::SdfBox { bounds, .. } if bounds == bar_f)),
        "fully covered title bar emits no SdfBox nodes"
    );
}

#[test]
fn disjoint_placed_backdrop_clips_never_collapse_into_their_bounding_box() {
    let _guard = adopt_theme(named("sci-fi").expect("sci-fi theme"), |_| {});
    let mut state = base_desktop_state();
    refresh_scene(&mut state);

    let split_rect = Rect {
        x: 40,
        y: 40,
        width: 240,
        height: 100,
    };
    let left_clip = Rect {
        x: 40,
        y: 40,
        width: 80,
        height: 100,
    };
    let right_clip = Rect {
        x: 200,
        y: 40,
        width: 80,
        height: 100,
    };
    let gap = seeddesk_scene::RectF::new(120.0, 40.0, 80.0, 100.0);

    let culled_rect = Rect {
        x: 400,
        y: 40,
        width: 120,
        height: 80,
    };
    let outside_clip = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 30,
    };

    state.appearance.gpu_scene.scene_backdrops.clear();
    state
        .appearance
        .gpu_scene
        .scene_backdrops
        .push(SceneBackdrop {
            solid_elements_before: 0,
            value: ProtocolBackdropBlur {
                shape: BoxShape {
                    rectangle: SceneRect::from_logical(split_rect),
                    corners: [BoxCorner::Square; 4],
                },
                blur_radius: 12 * SCENE_UNITS_PER_PIXEL as u32,
                tint: [20, 30, 40, 128],
            },
            clip: vec![
                SceneRect::from_logical(left_clip),
                SceneRect::from_logical(right_clip),
            ],
        });
    state
        .appearance
        .gpu_scene
        .scene_backdrops
        .push(SceneBackdrop {
            solid_elements_before: 0,
            value: ProtocolBackdropBlur {
                shape: BoxShape {
                    rectangle: SceneRect::from_logical(culled_rect),
                    corners: [BoxCorner::Square; 4],
                },
                blur_radius: 12 * SCENE_UNITS_PER_PIXEL as u32,
                tint: [20, 30, 40, 128],
            },
            clip: vec![SceneRect::from_logical(outside_clip)],
        });

    fresh_emit(&mut state);
    let tree = decode_tree_from_reset(&visible_payload(&state));
    let evaluated = tree.evaluate(&FrameEvalContext::default());

    let split_clips: Vec<_> = evaluated
        .nodes
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::BackdropBlur { bounds, .. } if bounds == rect_f(split_rect) => node.clip,
            _ => None,
        })
        .collect();
    assert_eq!(split_clips, vec![rect_f(left_clip), rect_f(right_clip)]);
    assert!(split_clips.iter().all(|clip| clip.intersect(gap).is_none()));

    assert!(
        !evaluated.nodes.iter().any(
            |node| matches!(node.kind, NodeKind::BackdropBlur { bounds, .. } if bounds == rect_f(culled_rect))
        ),
        "a non-empty clip outside the backdrop must cull it rather than draw unclipped"
    );
}
