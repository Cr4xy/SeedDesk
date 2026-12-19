use super::*;

use super::spliced_composition;

/// Max encoded [`DesktopState::persistent_state`] size; kept far below the message limit because
/// the broker persists and reloads it whole for user choices, not logs or caches.
pub const MAX_PERSISTENT_STATE_BYTES: usize = 64 * 1024;
/// Bounds on `wake_after_micros`: 4 ms floor prevents event-loop spinning (each wake costs a full
/// state round trip + frame) while staying above refresh rates; 60 s ceiling bounds deadline math
/// (re-arm on wake).
pub const MIN_DESKTOP_WAKE_MICROS: u64 = 4_000;
pub const MAX_DESKTOP_WAKE_MICROS: u64 = 60_000_000;
/// Max keys buffered in a [`KeyboardHold`] before discarding *all* of them; prevents blind typing
/// beyond a few lines from landing in a window after the user looked away.
pub const MAX_HELD_KEYS: usize = 256;
pub const MAX_KEYBOARD_HOLD_MICROS: u64 = 15_000_000;

/// Discarded holds are spent and never restarted for the same launch_context; held keys stay only
/// in broker memory and are never logged, measured, or migrated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardHold {
    /// The nonzero [`DesktopAction::LaunchApplication`] context of the one
    /// launch whose first placed window receives the keys.
    pub launch_context: u64,
}

/// Max claimed pointer buttons; exceeds any supported mouse's non-primary buttons so declarations
/// stay a bounded list rather than a range.
pub const MAX_CLAIMED_POINTER_BUTTONS: usize = 8;
/// The evdev code of the left mouse button, which no desktop may claim: it is
/// how every program is worked, and a desktop that wants it for a while
/// already has its modal scene planes.
pub const PRIMARY_POINTER_BUTTON_CODE: u32 = 0x110;
/// The last evdev code of the mouse button block (`BTN_MOUSE`..`BTN_TASK`).
pub const LAST_MOUSE_BUTTON_CODE: u32 = 0x117;

/// The finger counts a desktop may claim touchpad swipes for. Two fingers
/// scroll every program and are never the desktop's; libinput reports no
/// swipe with more than five.
pub const CLAIMABLE_SWIPE_FINGERS: std::ops::RangeInclusive<u32> = 3..=5;

pub fn validate_claimed_swipe_fingers(fingers: &[u32]) -> Result<()> {
    for (index, count) in fingers.iter().enumerate() {
        if !CLAIMABLE_SWIPE_FINGERS.contains(count) {
            bail!("the desktop claimed touchpad swipes with {count} fingers, which it may not");
        }
        if fingers[..index].contains(count) {
            bail!("the desktop claimed touchpad swipes with {count} fingers twice");
        }
    }
    Ok(())
}

/// Freezes app-visible pointer position/focus and suppresses buttons during a desktop gesture so
/// [`DesktopAction::ScrollWindow`] stays anchored to the initial target regardless of hand travel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerHold {
    pub window: u64,
}

pub fn validate_claimed_pointer_buttons(buttons: &[u32]) -> Result<()> {
    if buttons.len() > MAX_CLAIMED_POINTER_BUTTONS {
        bail!(
            "the desktop claimed {} pointer buttons, above the limit of \
             {MAX_CLAIMED_POINTER_BUTTONS}",
            buttons.len()
        );
    }
    for (index, button) in buttons.iter().enumerate() {
        if *button == PRIMARY_POINTER_BUTTON_CODE {
            bail!("the desktop may not claim the primary pointer button");
        }
        if !(PRIMARY_POINTER_BUTTON_CODE..=LAST_MOUSE_BUTTON_CODE).contains(button) {
            bail!("the desktop claimed {button:#x}, which is not a mouse button");
        }
        if buttons[..index].contains(button) {
            bail!("the desktop claimed pointer button {button:#x} twice");
        }
    }
    Ok(())
}

/// Seat-accepted keyboard layout, lock states, and input continuity; `epoch` bumps on device
/// removal, new keymap, or effective group change, requiring consumers to end held actions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopKeyboard {
    pub policy: Option<KeyboardPolicy>,
    pub group: u32,
    pub group_count: u32,
    pub num_lock: bool,
    /// Effective Caps Lock state from the seat's compiled XKB map; broker-owned because tracking
    /// Caps Lock key presses in a generation breaks across VT switches, extra keyboards, and keymap
    /// changes.
    pub caps_lock: bool,
    /// XKB level selectors outside the standard shortcut modifier vocabulary.
    pub other_modifiers: bool,
    pub timestamp_millis: u64,
    pub epoch: u64,
    /// Accepted map/device continuity. Effective group changes retire input
    /// leases through `epoch`, while per-window layout choices keep this identity.
    pub map_epoch: u64,
    pub input_method: DesktopInputMethod,
}

/// Seat's accepted [`InputMethodPolicy`] (for generation diffing) and broker-owned `connected`
/// state (`zwp_input_method_v2` binding presence, observable only by the broker).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopInputMethod {
    pub policy: InputMethodPolicy,
    pub connected: bool,
    /// The accepted, enabled engine actually holds this seat's keyboard grab.
    pub grabbed: bool,
}

/// One broker-issued drag identity, unique for this seat's lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DesktopDragId(pub u64);

/// Content-free facts about the real data-device grab. A native pointer file offer
/// permits destination exposure; it grants no payload or drop authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveDrag {
    pub id: DesktopDragId,
    /// True when a native pointer source advertises text/uri-list; contents are uninspected and
    /// this grants no file or drop authority.
    pub native_files: bool,
}

/// Operations performed by trusted desktop code on behalf of a theme.
/// These are independent of permissions sent to a renderer or a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopThemeOperation {
    ReactToWindows,
    DeformWindows,
    LinkControls,
    ReadPointer,
}

/// The broker's current decision for one exact theme. No path, window data
/// or input event is handed to a theme. Absence withdraws all operations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopThemeAccess {
    pub reference: String,
    pub commit: Option<String>,
    pub preview_owner: Option<String>,
    /// SHA-256 of the embedded bytes, or of the complete catalogue request
    /// (which includes the source digest as well as each requested right).
    pub identity: [u8; 32],
    pub operations: Vec<DesktopThemeOperation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopState {
    pub schema: u32,
    pub revision: u64,
    /// Content ID of the broker-supplied app catalog (sent only at restore/activation); echoed in
    /// every state to prove consistency without resending icon bytes per input event.
    pub repository_catalog_id: String,
    pub pointer: Point,
    /// Broker-owned cursor shape requested by the Wayland pointer-focused client; generations only
    /// observe it and decide how to render or whether hiding the cursor is allowed.
    pub pointer_cursor: PointerCursor,
    /// The current broker-owned drag, including through a generation reload.
    #[serde(deserialize_with = "Option::deserialize")]
    pub active_drag: Option<ActiveDrag>,
    pub activity: DesktopActivity,
    pub keyboard: DesktopKeyboard,
    /// Broker-owned destination continuity, never editable text or held keys.
    pub input_routing: DesktopInputRouting,
    pub power: PowerState,
    /// Standard application requests currently holding automatic idle policy
    /// off. The broker owns caller/resource lifetimes; the generation decides
    /// what these requests inhibit.
    pub idle_inhibitors: Vec<ApplicationIdleInhibitor>,
    pub outputs: Vec<Rect>,
    /// The physical displays behind `outputs`, in the same order.
    pub displays: Vec<DesktopDisplay>,
    /// Physically connected connectors with no scanout or desktop rectangle.
    /// Disjoint from `displays` by connector identity. Their actual advertised
    /// capabilities remain available to a complete re-enable transaction.
    pub disabled_displays: Vec<DesktopDisplay>,
    pub display_change: DisplayChange,
    /// Canonical windows in bottom-to-top stacking order; returning a reordered list restacks
    /// windows.
    pub windows: Vec<DesktopWindow>,
    #[serde(default)]
    pub remote_input: Vec<crate::window_access::RemoteWindowInput>,
    /// Client surfaces offered to the shell rather than laid out as windows,
    /// oldest first. The broker owns the list; where each one goes is the
    /// generation's answer in [`DesktopInlay::placement`].
    pub inlays: Vec<DesktopInlay>,
    /// Panels and overlays programs asked for with the standard layer shell,
    /// oldest first. The broker owns the list; where each one stands is the
    /// generation's answer in [`DesktopLayerSurface::placement`].
    #[serde(default)]
    pub layer_surfaces: Vec<DesktopLayerSurface>,
    /// The panel the generation lets hold the keyboard instead of a window.
    /// Generation-owned, like `focused_window`, which it overrides while set.
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub focused_layer_surface: Option<u64>,
    #[serde(default)]
    pub desktop_tools: DesktopToolState,
    /// Launches waiting for the person's answer about a link, oldest first.
    /// Broker-owned. See [`OpenPathLinkQuestion`].
    #[serde(default)]
    pub open_path_links: Vec<OpenPathLinkQuestion>,
    /// Active capture streams (oldest first); broker-owned and outlive generation reloads, so
    /// replacement generations read live recordings here rather than tracking them.
    pub captures: Vec<DesktopCapture>,
    /// The copies the clipboard history holds, newest first. Broker-owned,
    /// like `captures`: the generation asks for changes through actions and
    /// reads the broker's account here.
    pub clipboard_history: Vec<ClipboardHistoryEntry>,
    /// Broker-owned revocable service endpoints. A reload preserves these
    /// facts exactly or is rejected without changing any live resource.
    pub service_sockets: Vec<DesktopServiceSocketLease>,
    /// Broker-owned inventory from apps' private-bus inhibition/end-session services; generations
    /// observe it and drive phase actions but may not edit it.
    pub application_session_control: ApplicationSessionControl,
    #[serde(deserialize_with = "Option::deserialize")]
    pub focused_window: Option<u64>,
    #[serde(default)]
    pub target_geometry: DesktopTargetGeometry,
    /// Broker-owned and revocable, including during a live preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_access: Option<std::sync::Arc<DesktopThemeAccess>>,
    /// Typing the generation asks the broker to keep for a launch whose window
    /// has not arrived. Generation-owned policy: the broker only carries it
    /// out, and reports nothing back through it.
    #[serde(deserialize_with = "Option::deserialize")]
    pub keyboard_hold: Option<KeyboardHold>,
    /// Evdev mouse buttons withheld from apps (both press and release) and routed to the generation
    /// until returned via [`DesktopAction::ReturnPointerClick`].
    pub claimed_pointer_buttons: Vec<u32>,
    /// Swipe finger counts withheld from apps (begin, update, end routed as
    /// [`DesktopEvent::TouchpadSwipe`]); the broker stops honoring claims if the generation fails.
    pub claimed_swipe_fingers: Vec<u32>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pointer_hold: Option<PointerHold>,
    /// Temporarily lends a program's held pointer to the desktop without notifying the program or
    /// breaking its hold (restores position on return, blocks new holds, no-ops if unheld);
    /// released if the generation fails.
    pub pointer_borrowed: bool,
    pub input_access: InputAccess,
    #[serde(default)]
    pub keyboard_delivery: Option<KeyboardDeliveryLease>,
    /// Canonical protocol requests and actual lease state; changed independently of keys.
    #[serde(default)]
    pub keyboard_delivery_state: KeyboardDeliveryState,
    pub appearance: DesktopAppearance,
    pub scene: Vec<SolidSceneElement>,
    /// Raster placements interleaved into `scene` via
    /// [`RasterSceneElement::solid_elements_before`]; split out so solid geometry stays fixed-width
    /// while labels/icons travel as single base64 images.
    pub scene_rasters: Vec<RasterSceneElement>,
    /// Content identity of scene/scene_rasters; requests omit elements, and responses echoing
    /// scene_id with empty lists leave the scene unchanged.
    pub scene_id: u64,
    /// Defines what prefix/suffix of `scene` is kept when a response splices an update; always
    /// `None` in requests, at rest, and in full-scene responses (see [`CompositionSplice`]).
    #[serde(deserialize_with = "Option::deserialize")]
    pub scene_splice: Option<CompositionSplice>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub scene_raster_splice: Option<CompositionSplice>,
    /// Privacy-filtered shell scene for app monitor capture and SeedDesk's recorder (omits consent
    /// prompts and capture indicators, while still screenshots use `scene`).
    pub capture_scene: Vec<SolidSceneElement>,
    /// Raster placements interleaved with the privacy-filtered capture scene.
    /// This remains independent of `scene_rasters`, so rasterized consent art
    /// can never enter an already-approved stream by sharing the visible list.
    pub capture_scene_rasters: Vec<RasterSceneElement>,
    pub capture_scene_id: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub capture_scene_splice: Option<CompositionSplice>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub capture_scene_raster_splice: Option<CompositionSplice>,
    /// Z-plane of `capture_scene` vs. captured client surfaces, independent of
    /// `appearance.scene_plane` so modal scanout curtains cannot leak into or reorder captures.
    pub capture_scene_plane: ScenePlane,
    /// Desktop art drawn over background color and under windows; separate from `scene` so frequent
    /// shell updates (clock ticks, hover) do not force desktop elements back onto the wire.
    pub background: Vec<SolidSceneElement>,
    pub background_rasters: Vec<RasterSceneElement>,
    pub background_id: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub background_splice: Option<CompositionSplice>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub background_raster_splice: Option<CompositionSplice>,
    pub generation_state: serde_json::Value,
    /// Opaque generation state persisted across broker restarts (whereas `generation_state` only
    /// crosses reloads); broker stores changes without inspecting contents.
    pub persistent_state: serde_json::Value,
    /// Exact broker custody; generation policy may observe but never rewrite it.
    pub prepared_executables: Vec<PreparedExecutable>,
    /// Broker-owned cgroup validation failure state; generation shows the warning and may request
    /// [`DesktopAction::RetryBackgroundWork`], never edit this field.
    #[serde(deserialize_with = "Option::deserialize")]
    pub background_work_unavailable: Option<BackgroundWorkUnavailable>,
    /// Broker keeps at most one wake-up and never pushes its deadline later; must lie in
    /// MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS.
    #[serde(deserialize_with = "Option::deserialize")]
    pub wake_after_micros: Option<u64>,
}

impl DesktopState {
    /// Written field-by-field intentionally so new fields force an explicit send decision and
    /// scenes are never cloned only to be dropped.
    #[must_use]
    pub fn for_generation(&self) -> Self {
        Self {
            schema: self.schema,
            revision: self.revision,
            repository_catalog_id: self.repository_catalog_id.clone(),
            pointer: self.pointer,
            pointer_cursor: self.pointer_cursor,
            active_drag: self.active_drag,
            activity: self.activity,
            keyboard: self.keyboard.clone(),
            input_routing: self.input_routing,
            power: self.power.clone(),
            idle_inhibitors: self.idle_inhibitors.clone(),
            outputs: self.outputs.clone(),
            displays: self.displays.clone(),
            disabled_displays: self.disabled_displays.clone(),
            display_change: self.display_change.clone(),
            windows: self.windows.clone(),
            remote_input: self.remote_input.clone(),
            inlays: self.inlays.clone(),
            layer_surfaces: self.layer_surfaces.clone(),
            focused_layer_surface: self.focused_layer_surface,
            desktop_tools: self.desktop_tools.clone(),
            open_path_links: self.open_path_links.clone(),
            captures: self.captures.clone(),
            clipboard_history: self.clipboard_history.clone(),
            service_sockets: self.service_sockets.clone(),
            application_session_control: self.application_session_control.clone(),
            focused_window: self.focused_window,
            target_geometry: self.target_geometry.clone(),
            theme_access: self.theme_access.clone(),
            keyboard_hold: self.keyboard_hold,
            claimed_pointer_buttons: self.claimed_pointer_buttons.clone(),
            claimed_swipe_fingers: self.claimed_swipe_fingers.clone(),
            pointer_hold: self.pointer_hold,
            pointer_borrowed: self.pointer_borrowed,
            input_access: self.input_access,
            keyboard_delivery: self.keyboard_delivery,
            keyboard_delivery_state: self.keyboard_delivery_state.clone(),
            appearance: DesktopAppearance {
                gpu_scene: self.appearance.gpu_scene.clone(),
                output_colors: self.appearance.output_colors.clone(),
                background_rgba: self.appearance.background_rgba,
                x_settings: self.appearance.x_settings.clone(),
                x_resources: self.appearance.x_resources.clone(),
                cursor: Vec::new(),
                cursor_swing: None,
                cursor_sleep: None,
                cursor_dizzy: None,
                cursor_comet: None,
                cursor_companion: None,
                foreground: Vec::new(),
                decorative_overlay: DecorativeOverlay::default(),
                window_overlays: self.appearance.window_overlays.clone(),
                cursor_presentation: CursorPresentation::Generation,
                scene_plane: self.appearance.scene_plane,
                lock_screen: self.appearance.lock_screen,
                credential_prompt: self.appearance.credential_prompt,
                held_desktop_frame: self.appearance.held_desktop_frame,
                zoom_percent: self.appearance.zoom_percent,
                zoom_anchor: self.appearance.zoom_anchor,
                unmagnified: self.appearance.unmagnified.clone(),
                observe_target_geometry: self.appearance.observe_target_geometry,
            },
            scene: Vec::new(),
            scene_rasters: Vec::new(),
            scene_id: self.scene_id,
            scene_splice: None,
            scene_raster_splice: None,
            capture_scene: Vec::new(),
            capture_scene_rasters: Vec::new(),
            capture_scene_id: self.capture_scene_id,
            capture_scene_splice: None,
            capture_scene_raster_splice: None,
            capture_scene_plane: self.capture_scene_plane,
            background: Vec::new(),
            background_rasters: Vec::new(),
            background_id: self.background_id,
            background_splice: None,
            background_raster_splice: None,
            generation_state: self.generation_state.clone(),
            persistent_state: self.persistent_state.clone(),
            prepared_executables: self.prepared_executables.clone(),
            background_work_unavailable: self.background_work_unavailable.clone(),
            wake_after_micros: None,
        }
    }

    /// Rebuilds spliced compositions against `held`; must run before validation so every
    /// composition rule and ID check inspects the resolved result uniformly.
    pub fn resolve_composition_splices_from(&mut self, held: &Self) -> Result<()> {
        if let Some(splice) = self.scene_splice.take() {
            self.scene = spliced_composition(
                "declarative scene",
                &held.scene,
                splice,
                std::mem::take(&mut self.scene),
            )?;
        }
        if let Some(splice) = self.scene_raster_splice.take() {
            self.scene_rasters = spliced_composition(
                "declarative scene raster list",
                &held.scene_rasters,
                splice,
                std::mem::take(&mut self.scene_rasters),
            )?;
        }
        if let Some(splice) = self.background_splice.take() {
            self.background = spliced_composition(
                "desktop background",
                &held.background,
                splice,
                std::mem::take(&mut self.background),
            )?;
        }
        if let Some(splice) = self.background_raster_splice.take() {
            self.background_rasters = spliced_composition(
                "desktop background raster list",
                &held.background_rasters,
                splice,
                std::mem::take(&mut self.background_rasters),
            )?;
        }
        if let Some(splice) = self.capture_scene_splice.take() {
            self.capture_scene = spliced_composition(
                "application-capture scene",
                &held.capture_scene,
                splice,
                std::mem::take(&mut self.capture_scene),
            )?;
        }
        if let Some(splice) = self.capture_scene_raster_splice.take() {
            self.capture_scene_rasters = spliced_composition(
                "application-capture scene raster list",
                &held.capture_scene_rasters,
                splice,
                std::mem::take(&mut self.capture_scene_rasters),
            )?;
        }
        Ok(())
    }

    /// Must run after splice resolution and before validation so named images are hash-checked and
    /// reuse held's allocations.
    pub fn resolve_held_raster_images_from(&mut self, held: &Self) -> Result<()> {
        resolve_held_raster_images(
            [
                &mut self.scene_rasters,
                &mut self.capture_scene_rasters,
                &mut self.background_rasters,
            ],
            [
                &held.scene_rasters,
                &held.capture_scene_rasters,
                &held.background_rasters,
            ],
        )
    }

    /// Fills in the scene a response left out because it is the one `held` is
    /// already showing, so that everything downstream of validation sees a
    /// complete desktop rather than the shorthand it arrived as.
    pub fn adopt_unchanged_scene_from(&mut self, held: &Self) {
        if self.scene_id == held.scene_id && self.scene.is_empty() && self.scene_rasters.is_empty()
        {
            self.scene.clone_from(&held.scene);
            self.scene_rasters.clone_from(&held.scene_rasters);
        }
        if self.background_id == held.background_id
            && self.background.is_empty()
            && self.background_rasters.is_empty()
        {
            self.background.clone_from(&held.background);
            self.background_rasters.clone_from(&held.background_rasters);
        }
        if self.capture_scene_id == held.capture_scene_id
            && self.capture_scene.is_empty()
            && self.capture_scene_rasters.is_empty()
        {
            self.capture_scene.clone_from(&held.capture_scene);
            self.capture_scene_rasters
                .clone_from(&held.capture_scene_rasters);
        }
    }
}

#[cfg(test)]
pub(super) fn state() -> DesktopState {
    DesktopState {
        schema: DESKTOP_STATE_SCHEMA,
        revision: 7,
        repository_catalog_id: String::new(),
        pointer: Point { x: 10.0, y: 20.0 },
        pointer_cursor: PointerCursor::Default,
        active_drag: None,
        activity: DesktopActivity::default(),
        keyboard: DesktopKeyboard::default(),
        input_routing: DesktopInputRouting::default(),
        power: PowerState::default(),
        idle_inhibitors: Vec::new(),
        remote_input: Vec::new(),
        outputs: vec![Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }],
        displays: vec![super::display::display("card0-DP-1", true)],
        disabled_displays: Vec::new(),
        display_change: DisplayChange::Idle,
        windows: vec![DesktopWindow {
            id: 9,
            rectangle: Rect {
                x: 10,
                y: 20,
                width: 900,
                height: 600,
            },
            mapped: true,
            application_id: Some("test-application".to_owned()),
            application_instance: None,
            external_parent_handles: Vec::new(),
            client_modal: false,
            launch_context: 0,
            client_connection: 0,
            client_app_id: "com.example.TestProgram".to_owned(),
            menu_entries: Vec::new(),
            title: "Test Window".to_owned(),
            decoration: WindowDecoration::Client,
            parent: None,
            arrival: WindowArrival::Launched,
            client_size: None,
            size_limits: WindowSizeLimits::default(),
            presentation: WindowPresentation::default(),
        }],
        inlays: Vec::new(),
        layer_surfaces: Vec::new(),
        focused_layer_surface: None,
        desktop_tools: DesktopToolState::default(),
        open_path_links: Vec::new(),
        captures: Vec::new(),
        clipboard_history: Vec::new(),
        service_sockets: Vec::new(),
        application_session_control: ApplicationSessionControl::default(),
        focused_window: Some(9),
        target_geometry: DesktopTargetGeometry::default(),
        theme_access: None,
        keyboard_hold: None,
        claimed_pointer_buttons: Vec::new(),
        claimed_swipe_fingers: Vec::new(),
        pointer_hold: None,
        pointer_borrowed: false,
        input_access: InputAccess::default(),
        keyboard_delivery: None,
        keyboard_delivery_state: KeyboardDeliveryState::default(),
        appearance: DesktopAppearance::default(),
        scene: Vec::new(),
        scene_rasters: Vec::new(),
        scene_id: scene_identity(&[]),
        scene_splice: None,
        scene_raster_splice: None,
        capture_scene: Vec::new(),
        capture_scene_rasters: Vec::new(),
        capture_scene_id: scene_identity(&[]),
        capture_scene_splice: None,
        capture_scene_raster_splice: None,
        capture_scene_plane: ScenePlane::Chrome,
        background: Vec::new(),
        background_rasters: Vec::new(),
        background_id: scene_identity(&[]),
        background_splice: None,
        background_raster_splice: None,
        generation_state: serde_json::Value::Null,
        persistent_state: serde_json::Value::Null,
        prepared_executables: Vec::new(),
        background_work_unavailable: None,
        wake_after_micros: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn state_wire_required_fields_wake_bounds_and_persistent_state_limit() {
        let before = state();
        let mut encoded = serde_json::to_value(&before).unwrap();
        assert!(encoded
            .get("wake_after_micros")
            .is_some_and(serde_json::Value::is_null));
        encoded.as_object_mut().unwrap().remove("wake_after_micros");
        assert!(serde_json::from_value::<DesktopState>(encoded).is_err());

        for (micros, ok) in [
            (None, true),
            (Some(MIN_DESKTOP_WAKE_MICROS), true),
            (Some(MIN_DESKTOP_WAKE_MICROS + 1), true),
            (Some(MAX_DESKTOP_WAKE_MICROS), true),
            (Some(0), false),
            (Some(MIN_DESKTOP_WAKE_MICROS - 1), false),
            (Some(MAX_DESKTOP_WAKE_MICROS + 1), false),
        ] {
            let mut after = before.clone();
            after.wake_after_micros = micros;
            assert_eq!(validate_migration(&before, &after).is_ok(), ok);
        }
        let mut held = before.clone();
        held.wake_after_micros = Some(MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(held.for_generation().wake_after_micros, None);

        let mut after = before.clone();
        after.persistent_state = serde_json::json!({ "hidden_bars": ["card0-DP-2"] });
        validate_migration(&before, &after).unwrap();
        let mut oversized = before.clone();
        oversized.persistent_state =
            serde_json::json!({ "blob": "x".repeat(MAX_PERSISTENT_STATE_BYTES) });
        assert!(validate_migration(&before, &oversized).is_err());
        validate_migration(&oversized, &oversized).unwrap();
    }
}
