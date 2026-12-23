//! The desktop as it travels between a broker and a generation that are both
//! already holding it: what changed, and nothing else.
//!
//! A [`BrokerRequest::Restore`] hands a generation the whole desktop once.
//! From then on both processes keep it: the broker as the canonical state it
//! owns, the generation as the view it was last handed plus the private state
//! only it holds. An ordinary event then carries the event and the few fields
//! of the desktop that differ from what the generation last answered — for a
//! pointer motion, the event and the activity counter — and the answer carries
//! the fields the generation changed, which for a motion that moved nothing
//! the shell draws is nothing at all.
//!
//! Both ends rebuild the complete state before anything reads it: the broker's
//! validation and the generation's policy never meet a message, only a desktop.
//! A field is therefore named here either because it differs or not at all,
//! and a receiver whose held state disagrees with the sender's has lost track
//! of which desktop the two of them are talking about — the transport treats
//! that as a broken exchange, never as something to reconcile.

use super::*;

/// Reads a field that is present as `Some`, a present `null` included, so that
/// a changed optional field can say "now absent" and an unchanged one says
/// nothing at all.
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Declares a diff/apply struct: `fields` diff against the handed state, whereas `outputs`
/// (generation-composed per answer) diff against the previous answer (see
/// [`DesktopChanges::answer`]).
macro_rules! change_set {
    (
        $(#[$meta:meta])*
        $name:ident for $state:ty {
            always { $($(#[$plain_meta:meta])* $plain:ident : $plain_ty:ty;)* }
            fields { $($field:ident : $ty:ty = $($segment:ident).+),* $(,)? }
            outputs { $($output:ident : $output_ty:ty = $($output_segment:ident).+),* $(,)? }
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            $($(#[$plain_meta])* pub $plain: $plain_ty,)*
            $(
                #[serde(
                    default,
                    skip_serializing_if = "Option::is_none",
                    deserialize_with = "present"
                )]
                pub $field: Option<$ty>,
            )*
            $(
                #[serde(
                    default,
                    skip_serializing_if = "Option::is_none",
                    deserialize_with = "present"
                )]
                pub $output: Option<$output_ty>,
            )*
        }

        impl $name {
            /// Names every field of `to` that differs from `from`.
            #[allow(unused_variables)]
            fn compare_fields(&mut self, from: &$state, to: &$state) {
                $(
                    self.$field = (from$(.$segment)+ != to$(.$segment)+)
                        .then(|| to$(.$segment)+.clone());
                )*
            }

            /// Writes every field this change set names into `state`.
            #[allow(unused_variables)]
            fn write_fields_into(&mut self, state: &mut $state) {
                $(
                    if let Some(value) = self.$field.take() {
                        state$(.$segment)+ = value;
                    }
                )*
                $(
                    if let Some(value) = self.$output.take() {
                        state$(.$output_segment)+ = value;
                    }
                )*
            }

            #[allow(dead_code)]
            fn fields_are_empty(&self) -> bool {
                true $(&& self.$field.is_none())*
            }

            #[allow(dead_code)]
            fn outputs_are_empty(&self) -> bool {
                true $(&& self.$output.is_none())*
            }
        }
    };
}

change_set! {
    /// Incremental desktop state diff (fields replace whole except [`WindowChanges`]);
    /// intentionally omits generation-private state, handshake-settled `schema`, and broker-only
    /// `revision`.
    DesktopChanges for DesktopState {
        always {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            windows: Option<WindowChanges>;
            #[serde(default, skip_serializing_if = "Option::is_none")]
            gpu_scene: Option<GpuSceneChanges>;
        }
        fields {
            repository_catalog_id: String = repository_catalog_id,
            pointer: Point = pointer,
            pointer_cursor: PointerCursor = pointer_cursor,
            active_drag: Option<ActiveDrag> = active_drag,
            activity_serial: u64 = activity.serial,
            activity_idle_micros: u64 = activity.idle_micros,
            keyboard: DesktopKeyboard = keyboard,
            input_routing: DesktopInputRouting = input_routing,
            power: PowerState = power,
            idle_inhibitors: Vec<ApplicationIdleInhibitor> = idle_inhibitors,
            outputs: Vec<Rect> = outputs,
            displays: Vec<DesktopDisplay> = displays,
            disabled_displays: Vec<DesktopDisplay> = disabled_displays,
            display_change: DisplayChange = display_change,
            remote_input: Vec<crate::window_access::RemoteWindowInput> = remote_input,
            inlays: Vec<DesktopInlay> = inlays,
            layer_surfaces: Vec<DesktopLayerSurface> = layer_surfaces,
            focused_layer_surface: Option<u64> = focused_layer_surface,
            desktop_tools: DesktopToolState = desktop_tools,
            open_path_links: Vec<OpenPathLinkQuestion> = open_path_links,
            captures: Vec<DesktopCapture> = captures,
            clipboard_history: Vec<ClipboardHistoryEntry> = clipboard_history,
            service_sockets: Vec<DesktopServiceSocketLease> = service_sockets,
            application_session_control: ApplicationSessionControl = application_session_control,
            focused_window: Option<u64> = focused_window,
            target_geometry: DesktopTargetGeometry = target_geometry,
            theme_access: Option<std::sync::Arc<DesktopThemeAccess>> = theme_access,
            keyboard_hold: Option<KeyboardHold> = keyboard_hold,
            claimed_pointer_buttons: Vec<u32> = claimed_pointer_buttons,
            claimed_swipe_fingers: Vec<u32> = claimed_swipe_fingers,
            pointer_hold: Option<PointerHold> = pointer_hold,
            pointer_borrowed: bool = pointer_borrowed,
            input_access: InputAccess = input_access,
            keyboard_delivery: Option<KeyboardDeliveryLease> = keyboard_delivery,
            keyboard_delivery_state: KeyboardDeliveryState = keyboard_delivery_state,
            output_colors: Vec<OutputColorDeclaration> = appearance.output_colors,
            background_rgba: [u8; 4] = appearance.background_rgba,
            x_settings: BTreeMap<String, DesktopXSetting> = appearance.x_settings,
            x_resources: BTreeMap<String, DesktopXResource> = appearance.x_resources,
            window_overlays: Vec<WindowOverlay> = appearance.window_overlays,
            scene_plane: ScenePlane = appearance.scene_plane,
            lock_screen: bool = appearance.lock_screen,
            credential_prompt: bool = appearance.credential_prompt,
            held_desktop_frame: Option<HeldDesktopFrame> = appearance.held_desktop_frame,
            zoom_percent: Option<u32> = appearance.zoom_percent,
            zoom_anchor: Option<Rect> = appearance.zoom_anchor,
            unmagnified: UnmagnifiedArt = appearance.unmagnified,
            observe_target_geometry: bool = appearance.observe_target_geometry,
            scene: Vec<SolidSceneElement> = scene,
            scene_rasters: Vec<RasterSceneElement> = scene_rasters,
            scene_id: u64 = scene_id,
            scene_splice: Option<CompositionSplice> = scene_splice,
            scene_raster_splice: Option<CompositionSplice> = scene_raster_splice,
            capture_scene: Vec<SolidSceneElement> = capture_scene,
            capture_scene_rasters: Vec<RasterSceneElement> = capture_scene_rasters,
            capture_scene_id: u64 = capture_scene_id,
            capture_scene_splice: Option<CompositionSplice> = capture_scene_splice,
            capture_scene_raster_splice: Option<CompositionSplice> = capture_scene_raster_splice,
            capture_scene_plane: ScenePlane = capture_scene_plane,
            background: Vec<SolidSceneElement> = background,
            background_rasters: Vec<RasterSceneElement> = background_rasters,
            background_id: u64 = background_id,
            background_splice: Option<CompositionSplice> = background_splice,
            background_raster_splice: Option<CompositionSplice> = background_raster_splice,
            persistent_state: serde_json::Value = persistent_state,
            prepared_executables: Vec<PreparedExecutable> = prepared_executables,
            background_work_unavailable: Option<BackgroundWorkUnavailable> =
                background_work_unavailable,
        }
        outputs {
            cursor: Vec<CursorSpan> = appearance.cursor,
            cursor_swing: Option<CursorSwing> = appearance.cursor_swing,
            cursor_sleep: Option<CursorSleep> = appearance.cursor_sleep,
            cursor_dizzy: Option<CursorDizzy> = appearance.cursor_dizzy,
            cursor_comet: Option<CursorComet> = appearance.cursor_comet,
            cursor_companion: Option<CursorCompanion> = appearance.cursor_companion,
            foreground: Vec<SolidSceneElement> = appearance.foreground,
            decorative_overlay: DecorativeOverlay = appearance.decorative_overlay,
            cursor_presentation: CursorPresentation = appearance.cursor_presentation,
            wake_after_micros: Option<u64> = wake_after_micros,
        }
    }
}

change_set! {
    /// Incremental diff of [`GpuScene`] so high-frequency updates to one field
    /// (such as `retained_scene` deltas or `particles`) never re-serialize
    /// unchanged `scene_boxes`, `capture_boxes`, or shader lists.
    GpuSceneChanges for GpuScene {
        always {}
        fields {
            background: Vec<ScenePrimitive> = background,
            scene: Vec<ScenePrimitive> = scene,
            capture: Vec<ScenePrimitive> = capture,
            scene_boxes: Vec<SceneBox> = scene_boxes,
            scene_decorations: Vec<[u32; 2]> = scene_decorations,
            capture_boxes: Vec<SceneBox> = capture_boxes,
            scene_backdrops: Vec<SceneBackdrop> = scene_backdrops,
            capture_backdrops: Vec<SceneBackdrop> = capture_backdrops,
            scene_presentations: Vec<ScenePresentation> = scene_presentations,
            capture_presentations: Vec<ScenePresentation> = capture_presentations,
            windows: Vec<WindowVisualTransform> = windows,
            effect: Option<FullScreenEffect> = effect,
            particles: Vec<ParticleEmitter> = particles,
            custom_particle_sprites: Vec<CustomParticleSprite> = custom_particle_sprites,
            background_program: Option<BackgroundProgram> = background_program,
            retained_scene: Option<RetainedScenePayload> = retained_scene,
            capture_retained_scene: Option<RetainedScenePayload> = capture_retained_scene,
            theme_hint: Option<ActiveThemeHint> = theme_hint,
            chrome_slots: Vec<DesktopChromeSlot> = chrome_slots,
            control_impulses: Vec<DesktopControlImpulse> = control_impulses,
        }
        outputs {}
    }
}

impl GpuSceneChanges {
    #[must_use]
    pub fn between(from: &GpuScene, to: &GpuScene) -> Option<Self> {
        if from == to {
            return None;
        }
        let mut changes = Self::default();
        changes.compare_fields(from, to);
        (!changes.fields_are_empty()).then_some(changes)
    }

    pub fn write_into(mut self, target: &mut GpuScene) {
        self.write_fields_into(target);
    }
}

change_set! {
    WindowChange for DesktopWindow {
        always {
            id: u64;
        }
        fields {
            rectangle: Rect = rectangle,
            mapped: bool = mapped,
            application_id: Option<String> = application_id,
            application_instance: Option<DesktopApplicationInstance> = application_instance,
            external_parent_handles: Vec<String> = external_parent_handles,
            launch_context: u64 = launch_context,
            client_connection: u64 = client_connection,
            client_app_id: String = client_app_id,
            menu_entries: Vec<WindowMenuEntry> = menu_entries,
            title: String = title,
            decoration: WindowDecoration = decoration,
            parent: Option<u64> = parent,
            client_modal: bool = client_modal,
            arrival: WindowArrival = arrival,
            client_size: Option<WindowSize> = client_size,
            size_limits: WindowSizeLimits = size_limits,
            presentation: WindowPresentation = presentation,
        }
        outputs {}
    }
}

/// Window list delta; omits stacking order when it matches the implied order (surviving windows
/// keep relative order, new windows append in listed order).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowChanges {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<DesktopWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<WindowChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<u64>>,
}

impl WindowChanges {
    #[must_use]
    pub fn between(from: &[DesktopWindow], to: &[DesktopWindow]) -> Option<Self> {
        if from == to {
            return None;
        }
        let held = |id: u64| from.iter().find(|window| window.id == id);
        let mut changes = Self {
            removed: from
                .iter()
                .filter(|window| !to.iter().any(|next| next.id == window.id))
                .map(|window| window.id)
                .collect(),
            ..Self::default()
        };
        for window in to {
            match held(window.id) {
                Some(previous) => {
                    let mut change = WindowChange {
                        id: window.id,
                        ..WindowChange::default()
                    };
                    change.compare_fields(previous, window);
                    if !change.fields_are_empty() {
                        changes.changed.push(change);
                    }
                }
                None => changes.added.push(window.clone()),
            }
        }
        let implied = from
            .iter()
            .map(|window| window.id)
            .filter(|id| !changes.removed.contains(id))
            .chain(changes.added.iter().map(|window| window.id));
        if !implied.eq(to.iter().map(|window| window.id)) {
            changes.order = Some(to.iter().map(|window| window.id).collect());
        }
        Some(changes)
    }

    pub fn write_into(self, windows: &mut Vec<DesktopWindow>) -> Result<()> {
        for id in self.removed {
            let Some(index) = windows.iter().position(|window| window.id == id) else {
                bail!("a desktop change removed window {id}, which the receiver does not hold");
            };
            windows.remove(index);
        }
        for mut change in self.changed {
            let Some(window) = windows.iter_mut().find(|window| window.id == change.id) else {
                bail!(
                    "a desktop change changed window {}, which the receiver does not hold",
                    change.id
                );
            };
            change.write_fields_into(window);
        }
        for window in self.added {
            if windows.iter().any(|held| held.id == window.id) {
                bail!(
                    "a desktop change added window {}, which the receiver already holds",
                    window.id
                );
            }
            windows.push(window);
        }
        if let Some(order) = self.order {
            if order.len() != windows.len() {
                bail!("a desktop change restacked a different number of windows than it holds");
            }
            let mut ordered = Vec::with_capacity(windows.len());
            for id in order {
                let Some(index) = windows.iter().position(|window| window.id == id) else {
                    bail!(
                        "a desktop change restacked window {id}, which the receiver does not hold"
                    );
                };
                ordered.push(windows.swap_remove(index));
            }
            *windows = ordered;
        }
        Ok(())
    }
}

/// Generation-composed outputs omitted from requests; both peers retain the previous answer's
/// values so answers only transmit changes against that baseline.
#[derive(Clone, Debug, PartialEq)]
pub struct ComposedOutputs {
    pub cursor: Vec<CursorSpan>,
    pub cursor_swing: Option<CursorSwing>,
    pub cursor_sleep: Option<CursorSleep>,
    pub cursor_dizzy: Option<CursorDizzy>,
    pub cursor_comet: Option<CursorComet>,
    pub cursor_companion: Option<CursorCompanion>,
    pub foreground: Vec<SolidSceneElement>,
    pub decorative_overlay: DecorativeOverlay,
    pub cursor_presentation: CursorPresentation,
    pub wake_after_micros: Option<u64>,
}

impl Default for ComposedOutputs {
    fn default() -> Self {
        Self {
            cursor: Vec::new(),
            cursor_swing: None,
            cursor_sleep: None,
            cursor_dizzy: None,
            cursor_comet: None,
            cursor_companion: None,
            foreground: Vec::new(),
            decorative_overlay: DecorativeOverlay::default(),
            cursor_presentation: CursorPresentation::Generation,
            wake_after_micros: None,
        }
    }
}

impl ComposedOutputs {
    #[must_use]
    pub fn of(state: &DesktopState) -> Self {
        Self {
            cursor: state.appearance.cursor.clone(),
            cursor_swing: state.appearance.cursor_swing.clone(),
            cursor_sleep: state.appearance.cursor_sleep,
            cursor_dizzy: state.appearance.cursor_dizzy,
            cursor_comet: state.appearance.cursor_comet,
            cursor_companion: state.appearance.cursor_companion,
            foreground: state.appearance.foreground.clone(),
            decorative_overlay: state.appearance.decorative_overlay.clone(),
            cursor_presentation: state.appearance.cursor_presentation,
            wake_after_micros: state.wake_after_micros,
        }
    }
}

impl DesktopChanges {
    /// What the broker tells a generation holding `held` so that it holds
    /// `current`. Both are requests as [`DesktopState::for_generation`] shapes
    /// them, so the generation's own compositions never appear.
    #[must_use]
    pub fn request(held: &DesktopState, current: &DesktopState) -> Self {
        let mut changes = Self {
            windows: WindowChanges::between(&held.windows, &current.windows),
            gpu_scene: GpuSceneChanges::between(
                &held.appearance.gpu_scene,
                &current.appearance.gpu_scene,
            ),
            ..Self::default()
        };
        changes.compare_fields(held, current);
        changes
    }

    #[must_use]
    pub fn answer(
        handed: &DesktopState,
        answer: &DesktopState,
        previous: &ComposedOutputs,
    ) -> Self {
        let mut changes = Self {
            windows: WindowChanges::between(&handed.windows, &answer.windows),
            gpu_scene: GpuSceneChanges::between(
                &handed.appearance.gpu_scene,
                &answer.appearance.gpu_scene,
            ),
            ..Self::default()
        };
        changes.compare_fields(handed, answer);
        let appearance = &answer.appearance;
        changes.cursor = (previous.cursor != appearance.cursor).then(|| appearance.cursor.clone());
        changes.cursor_swing = (previous.cursor_swing != appearance.cursor_swing)
            .then(|| appearance.cursor_swing.clone());
        changes.cursor_sleep =
            (previous.cursor_sleep != appearance.cursor_sleep).then_some(appearance.cursor_sleep);
        changes.cursor_dizzy =
            (previous.cursor_dizzy != appearance.cursor_dizzy).then_some(appearance.cursor_dizzy);
        changes.cursor_comet =
            (previous.cursor_comet != appearance.cursor_comet).then_some(appearance.cursor_comet);
        changes.cursor_companion = (previous.cursor_companion != appearance.cursor_companion)
            .then_some(appearance.cursor_companion);
        changes.foreground =
            (previous.foreground != appearance.foreground).then(|| appearance.foreground.clone());
        changes.decorative_overlay = (previous.decorative_overlay != appearance.decorative_overlay)
            .then(|| appearance.decorative_overlay.clone());
        changes.cursor_presentation = (previous.cursor_presentation
            != appearance.cursor_presentation)
            .then_some(appearance.cursor_presentation);
        changes.wake_after_micros = (previous.wake_after_micros != answer.wake_after_micros)
            .then_some(answer.wake_after_micros);
        changes
    }

    pub fn write_request_into(self, state: &mut DesktopState) -> Result<()> {
        if !self.outputs_are_empty() {
            bail!("a desktop request named what only a generation composes");
        }
        self.write_into(state)
    }

    pub fn write_answer_into(
        self,
        handed: &mut DesktopState,
        previous: &ComposedOutputs,
    ) -> Result<()> {
        handed.appearance.cursor.clone_from(&previous.cursor);
        handed
            .appearance
            .cursor_swing
            .clone_from(&previous.cursor_swing);
        handed.appearance.cursor_sleep = previous.cursor_sleep;
        handed.appearance.cursor_dizzy = previous.cursor_dizzy;
        handed.appearance.cursor_comet = previous.cursor_comet;
        handed.appearance.cursor_companion = previous.cursor_companion;
        handed
            .appearance
            .foreground
            .clone_from(&previous.foreground);
        handed
            .appearance
            .decorative_overlay
            .clone_from(&previous.decorative_overlay);
        handed.appearance.cursor_presentation = previous.cursor_presentation;
        handed.wake_after_micros = previous.wake_after_micros;
        self.write_into(handed)
    }

    fn write_into(mut self, state: &mut DesktopState) -> Result<()> {
        if let Some(windows) = self.windows.take() {
            windows.write_into(&mut state.windows)?;
        }
        if let Some(gpu_scene) = self.gpu_scene.take() {
            gpu_scene.write_into(&mut state.appearance.gpu_scene);
        }
        self.write_fields_into(state);
        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.windows.is_none()
            && self.gpu_scene.is_none()
            && self.fields_are_empty()
            && self.outputs_are_empty()
    }
}

/// Mutates both peers' held state with pointer/input facts from an arriving event before diffing,
/// avoiding redundant diff fields; `input` marks physical key, motion, button, or scroll events.
pub fn write_event_facts(state: &mut DesktopState, pointer: Option<Point>, input: bool) {
    if let Some(pointer) = pointer {
        state.pointer = pointer;
    }
    if input {
        state.activity.idle_micros = 0;
    }
}

#[must_use]
pub fn event_pointer(event: &DesktopEvent) -> Option<Point> {
    match event {
        DesktopEvent::PointerMotion { position } | DesktopEvent::PointerButton { position, .. } => {
            Some(*position)
        }
        _ => None,
    }
}

/// Whether an event is a physical input the activity counter advances for.
#[must_use]
pub fn is_input_event(event: &DesktopEvent) -> bool {
    matches!(
        event,
        DesktopEvent::PointerMotion { .. }
            | DesktopEvent::PointerButton { .. }
            | DesktopEvent::PointerAxis { .. }
            | DesktopEvent::InputRouting {
                input: InputRoutingEvent::ClientContact { .. }
            }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64) -> DesktopWindow {
        let mut window = state::state().windows[0].clone();
        window.id = id;
        window
    }

    #[test]
    fn theme_authority_is_broker_only_and_withdraws_over_the_delta_wire() {
        let before = state::state();
        let mut allowed = before.clone();
        allowed.theme_access = Some(std::sync::Arc::new(DesktopThemeAccess {
            reference: "sample".into(),
            commit: None,
            preview_owner: None,
            identity: [3; 32],
            operations: vec![DesktopThemeOperation::LinkControls],
        }));
        let mut held = before.clone();
        for next in [&allowed, &before] {
            assert!(validate_migration(&held, next).is_err());
            let bytes = serde_json::to_vec(&DesktopChanges::request(&held, next)).unwrap();
            serde_json::from_slice::<DesktopChanges>(&bytes)
                .unwrap()
                .write_request_into(&mut held)
                .unwrap();
            assert_eq!(held.theme_access, next.theme_access);
            assert!(DesktopChanges::request(&held, next).is_empty());
        }
    }

    #[test]
    fn desktop_changes_requests_answers_windows_outputs_and_drags() {
        let held = state::state();
        let empty = DesktopChanges::request(&held, &held);
        assert!(empty.is_empty() && serde_json::to_string(&empty).unwrap() == "{}");

        let mut moved = held.clone();
        moved.pointer = Point {
            x: 1283.5,
            y: 943.25,
        };
        moved.activity = DesktopActivity {
            serial: 1_234_567,
            idle_micros: 0,
        };
        let event = DesktopEvent::PointerMotion {
            position: moved.pointer,
        };
        let mut baseline = held.clone();
        write_event_facts(&mut baseline, event_pointer(&event), is_input_event(&event));
        let wire = serde_json::to_vec(&WireRequest::event(
            event,
            AdoptedAnswer::default(),
            DesktopChanges::request(&baseline, &moved),
        ))
        .unwrap();
        assert!(wire.len() <= 100, "{} bytes", wire.len());

        let mut unfocused = held.clone();
        unfocused.focused_window = None;
        let mut rebuilt = held.clone();
        serde_json::from_str::<DesktopChanges>(
            &serde_json::to_string(&DesktopChanges::request(&held, &unfocused)).unwrap(),
        )
        .unwrap()
        .write_request_into(&mut rebuilt)
        .unwrap();
        assert_eq!(rebuilt, unfocused);

        let mut stacked = held.clone();
        stacked.windows = vec![window(1), window(2), window(3)];
        let mut current = stacked.clone();
        current.windows.remove(1);
        current.windows[0].rectangle.x += 40;
        current.windows.push(window(4));
        let wchange = DesktopChanges::request(&stacked, &current);
        let wd = wchange.windows.as_ref().unwrap();
        assert_eq!(
            (
                &wd.removed[..],
                wd.added.len(),
                wd.changed.len(),
                wd.changed[0].title.is_none(),
                wd.order.is_none()
            ),
            (&[2][..], 1, 1, true, true)
        );
        let mut rebuilt = stacked;
        serde_json::from_str::<DesktopChanges>(&serde_json::to_string(&wchange).unwrap())
            .unwrap()
            .write_request_into(&mut rebuilt)
            .unwrap();
        assert_eq!(rebuilt, current);
        let mut restacked = current.clone();
        restacked.windows.reverse();
        let rchange = DesktopChanges::request(&current, &restacked);
        assert!(rchange.windows.as_ref().unwrap().order.is_some());
        let mut rebuilt = current;
        rchange.write_request_into(&mut rebuilt).unwrap();
        assert_eq!(rebuilt, restacked);

        let mut renamed = held.clone();
        renamed.windows[0].title = "renamed".to_owned();
        let mut other = held.clone();
        other.windows[0].id = 77;
        assert!(DesktopChanges::request(&held, &renamed)
            .write_request_into(&mut other)
            .is_err());

        let handed = held.for_generation();
        let nothing = ComposedOutputs::default();
        let mut answer = handed.clone();
        answer.appearance.cursor = vec![CursorSpan {
            dx: 0,
            dy: 0,
            width: 1,
            height: 1,
            rgba: [0, 0, 0, 255],
        }];
        answer.wake_after_micros = Some(16_000);
        let first = DesktopChanges::answer(&handed, &answer, &nothing);
        assert!(first.cursor.is_some());
        let mut rebuilt = handed.clone();
        first.write_answer_into(&mut rebuilt, &nothing).unwrap();
        assert_eq!(rebuilt, answer);
        let composed = ComposedOutputs::of(&answer);
        let again = DesktopChanges::answer(&handed, &answer, &composed);
        assert!(again.is_empty());
        let mut rebuilt = handed.clone();
        again.write_answer_into(&mut rebuilt, &composed).unwrap();
        assert_eq!(rebuilt, answer);

        // The pointer's playful effects are composed with the arrow and
        // travel with it: an answer that left them out reached the broker
        // without them, so no Fun page switch ever showed on a display.
        let mut playful = answer.clone();
        let spans = u32::try_from(playful.appearance.cursor.len()).unwrap();
        playful.appearance.cursor_swing = Some(CursorSwing {
            links: vec![CursorSwingLink::new(spans, [0, 0])],
            end: [0, 4 * SCENE_UNITS_PER_PIXEL],
            physics: CursorSwingPhysics {
                mass_permille: 1000,
                stiffness: 250,
                drag_permille: 3000,
                gravity: 0,
                press_spin: 12_000,
                wheel_spin: 6_000,
                bounce: true,
                joint_friction_permille: 0,
                time_scale_permille: 1_000,
                length_scale_permille: 1_000,
            },
        });
        playful.appearance.cursor_sleep = Some(CursorSleep {
            after_ms: 60_000,
            fall_ms: 4_000,
            tilt_mrad: 785,
            sag_gravity: 1_500,
            zzz: true,
            zzz_rgba: [150, 180, 255, 255],
        });
        playful.appearance.cursor_dizzy = Some(CursorDizzy {
            id: 3,
            duration_ms: 2_500,
            stars: 3,
            star_rgba: [255, 214, 64, 255],
        });
        playful.appearance.cursor_comet = Some(CursorComet {
            tail_ms: 220,
            sparks: 30,
            cool_fire: [[255, 214, 140, 255]; 3],
            hot_fire: [[255, 255, 236, 255]; 3],
        });
        playful.appearance.cursor_companion = Some(CursorCompanion {
            size_percent: 100,
            seat: Some([11 * SCENE_UNITS_PER_PIXEL, 9 * SCENE_UNITS_PER_PIXEL]),
        });
        let encoded =
            serde_json::to_string(&DesktopChanges::answer(&handed, &playful, &composed)).unwrap();
        for field in [
            "cursor_swing",
            "cursor_sleep",
            "cursor_dizzy",
            "cursor_comet",
            "cursor_companion",
        ] {
            assert!(encoded.contains(field), "{field} left out of {encoded}");
        }
        let mut rebuilt = handed.clone();
        serde_json::from_str::<DesktopChanges>(&encoded)
            .unwrap()
            .write_answer_into(&mut rebuilt, &composed)
            .unwrap();
        assert_eq!(rebuilt, playful);
        let composed = ComposedOutputs::of(&playful);
        assert!(DesktopChanges::answer(&handed, &playful, &composed).is_empty());
        let encoded =
            serde_json::to_string(&DesktopChanges::answer(&handed, &answer, &composed)).unwrap();
        let mut rebuilt = handed.clone();
        serde_json::from_str::<DesktopChanges>(&encoded)
            .unwrap()
            .write_answer_into(&mut rebuilt, &composed)
            .unwrap();
        assert_eq!(rebuilt, answer);

        assert!(DesktopChanges {
            wake_after_micros: Some(Some(5_000)),
            ..DesktopChanges::default()
        }
        .write_request_into(&mut state::state())
        .is_err());

        let mut drag_held = held;
        for active in [
            Some(ActiveDrag {
                id: DesktopDragId(1),
                native_files: true,
            }),
            Some(ActiveDrag {
                id: DesktopDragId(2),
                native_files: false,
            }),
            None,
        ] {
            let mut next = drag_held.clone();
            next.active_drag = active;
            let encoded =
                serde_json::to_string(&DesktopChanges::request(&drag_held, &next)).unwrap();
            assert!(encoded.contains("active_drag"));
            serde_json::from_str::<DesktopChanges>(&encoded)
                .unwrap()
                .write_request_into(&mut drag_held)
                .unwrap();
            assert_eq!(drag_held, next);
            assert!(DesktopChanges::request(&drag_held, &next).is_empty());
            assert_eq!(next.for_generation().active_drag, active);
        }
    }

    #[test]
    fn credential_prompt_change_travels_over_the_delta_wire() {
        let held = state::state();
        assert!(!held.appearance.credential_prompt);
        let composed = ComposedOutputs::of(&held);

        let mut shown = held.clone();
        shown.appearance.credential_prompt = true;
        assert!(shown.for_generation().appearance.credential_prompt);

        let delta = DesktopChanges::answer(&held, &shown, &composed);
        assert!(!delta.is_empty());
        let encoded = serde_json::to_string(&delta).unwrap();
        assert!(encoded.contains("credential_prompt"));
        let mut rebuilt = held.clone();
        serde_json::from_str::<DesktopChanges>(&encoded)
            .unwrap()
            .write_answer_into(&mut rebuilt, &composed)
            .unwrap();
        assert_eq!(rebuilt, shown);
        assert!(DesktopChanges::answer(&shown, &shown, &composed).is_empty());

        let cleared_delta = DesktopChanges::answer(&shown, &held, &composed);
        assert!(!cleared_delta.is_empty());
        let cleared_encoded = serde_json::to_string(&cleared_delta).unwrap();
        let mut cleared = shown.clone();
        serde_json::from_str::<DesktopChanges>(&cleared_encoded)
            .unwrap()
            .write_answer_into(&mut cleared, &composed)
            .unwrap();
        assert_eq!(cleared, held);

        let req_delta = DesktopChanges::request(&held, &shown);
        let mut req_rebuilt = held.clone();
        serde_json::from_str::<DesktopChanges>(&serde_json::to_string(&req_delta).unwrap())
            .unwrap()
            .write_request_into(&mut req_rebuilt)
            .unwrap();
        assert_eq!(req_rebuilt, shown);
    }

    #[test]
    fn gpu_scene_diffs_per_field_and_decorative_overlay_sends_without_scene_boxes() {
        let mut base = state::state();
        base.appearance.gpu_scene.scene_boxes = vec![SceneBox {
            solid_elements_before: 0,
            value: ShapedBox {
                shape: BoxShape {
                    rectangle: SceneRect {
                        x: 0,
                        y: 0,
                        width: 40 * SCENE_UNITS_PER_PIXEL,
                        height: 20 * SCENE_UNITS_PER_PIXEL,
                    },
                    corners: [BoxCorner::Square; 4],
                },
                fill: BoxFill::Solid {
                    rgba: [200, 120, 40, 255],
                },
                border_width: 0,
                border_rgba: [0; 4],
                shadow: None,
            },
            clip: Vec::new(),
        }];
        let mut next = base.clone();
        next.appearance.gpu_scene.retained_scene = Some(RetainedScenePayload {
            scene_id: 1,
            revision: 4,
            is_full_reset: false,
            has_active_animations: false,
            delta_bytes: std::sync::Arc::from([1u8, 2, 3, 4]),
            chrome_windows: Vec::new(),
        });
        next.appearance.decorative_overlay.elements = vec![SolidSceneElement {
            rectangle: SceneRect {
                x: 10 * SCENE_UNITS_PER_PIXEL,
                y: 12 * SCENE_UNITS_PER_PIXEL,
                width: 4 * SCENE_UNITS_PER_PIXEL,
                height: 4 * SCENE_UNITS_PER_PIXEL,
            },
            rgba: [180, 40, 40, 200],
            pointer_opaque: false,
        }];

        let composed = ComposedOutputs::of(&base);
        let delta = DesktopChanges::answer(&base, &next, &composed);
        let wire = serde_json::to_value(&delta).unwrap();
        let gpu_wire = wire["gpu_scene"]
            .as_object()
            .expect("gpu_scene delta present");
        assert!(gpu_wire.contains_key("retained_scene"));
        assert!(
            !gpu_wire.contains_key("scene_boxes"),
            "unchanged scene_boxes must not re-serialize when only retained_scene changes: {wire}"
        );
        assert!(wire.get("decorative_overlay").is_some());

        let mut rebuilt = base.clone();
        serde_json::from_value::<DesktopChanges>(wire)
            .unwrap()
            .write_answer_into(&mut rebuilt, &composed)
            .unwrap();
        assert_eq!(rebuilt, next);
    }
}
