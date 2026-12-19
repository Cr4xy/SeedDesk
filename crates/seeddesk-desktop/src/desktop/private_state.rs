//! Desktop state combining the broker's `ProtocolDesktopState` with `Rc`-shared `GenerationState`
//! and `PersistentState`, kept opaque JSON on the wire so the broker cannot inspect them.
//! Decoded/encoded only at process boundaries (restore, durable settings, generation export,
//! tests); ordinary events never serialize them.

use super::*;
use seeddesk_core::desktop_protocol as protocol;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) use protocol::DesktopState as ProtocolDesktopState;

static NEXT_PRIVATE_VERSION: AtomicU64 = AtomicU64::new(1);
static NEXT_PRIVATE_POLICY_VERSION: AtomicU64 = AtomicU64::new(1);
static NEXT_PRIVATE_SEMANTIC_VERSION: AtomicU64 = AtomicU64::new(1);
static NEXT_PROTOCOL_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_private_version() -> u64 {
    NEXT_PRIVATE_VERSION.fetch_add(1, Ordering::Relaxed)
}

fn next_private_policy_version() -> u64 {
    NEXT_PRIVATE_POLICY_VERSION.fetch_add(1, Ordering::Relaxed)
}

fn next_private_semantic_version() -> u64 {
    NEXT_PRIVATE_SEMANTIC_VERSION.fetch_add(1, Ordering::Relaxed)
}

fn next_protocol_revision() -> u64 {
    NEXT_PROTOCOL_REVISION.fetch_add(1, Ordering::Relaxed)
}

pub(super) trait PrivateContents:
    Clone + Default + PartialEq + std::fmt::Debug + Serialize + serde::de::DeserializeOwned + 'static
{
    const NAME: &'static str;

    /// Retains incoming JSON until written so unmodified durable settings do not trigger broker
    /// writes.
    const RETAINS_WIRE: bool = false;

    fn admit(_wire: &serde_json::Value) -> Result<()> {
        Ok(())
    }
}

impl PrivateContents for GenerationState {
    const NAME: &'static str = "generation state";
}

impl PrivateContents for PersistentState {
    const NAME: &'static str = "persistent state";
    const RETAINS_WIRE: bool = true;

    fn admit(wire: &serde_json::Value) -> Result<()> {
        if serde_json::to_vec(wire)?.len()
            > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
        {
            bail!("persistent state exceeds its protocol bound");
        }
        Ok(())
    }
}

/// Copy-on-write `Rc`-shared private state so checkpoints, nested requests, and comparisons cost
/// only a refcount bump instead of cloning session notifications and window order.
pub(super) struct PrivateState<T> {
    held: std::result::Result<Rc<T>, Rc<RefusedPrivateState>>,
    /// The JSON value the state arrived as, kept while nothing has written
    /// it when [`PrivateContents::RETAINS_WIRE`] asks for that.
    wire: Option<Rc<serde_json::Value>>,
    /// True when the JSON arrived as null and nothing has been written since; reads as default, but
    /// restore and export distinguish uninitialized null from a written fresh-session state.
    absent: bool,
    /// Monotonic identity bumped on every decode or write; shared across clones.
    version: u64,
    /// Monotonic identity for policy/scene-visible fields; preserved across
    /// writes that only update bookkeeping no validator, migration invariant,
    /// or composition reads.
    policy_version: u64,
    /// Monotonic identity for shell-structure / accessibility-visible fields;
    /// preserved across writes that only update bookkeeping or idle-tick
    /// readings (`clock` when already set and not advancing the calendar,
    /// `frame_rates`) that cannot alter shell widget layout or occlusion.
    semantic_version: u64,
}

/// A JSON value this generation cannot hold, kept exactly as it arrived so
/// that validation refuses the request that carried it.
#[derive(Debug, PartialEq)]
struct RefusedPrivateState {
    wire: serde_json::Value,
    reason: String,
}

impl<T: PrivateContents> PrivateState<T> {
    /// The state a JSON value says, decoded once as it enters this process.
    /// A value this generation cannot decode is held as a refusal, which
    /// validation reports before any policy reads the state.
    pub(super) fn received(wire: serde_json::Value) -> Self {
        if wire.is_null() {
            return Self::default();
        }
        match T::admit(&wire).and_then(|()| decode_private::<T>(&wire)) {
            Ok(value) => Self {
                held: Ok(Rc::new(value)),
                wire: T::RETAINS_WIRE.then(|| Rc::new(wire)),
                absent: false,
                version: next_private_version(),
                policy_version: next_private_policy_version(),
                semantic_version: next_private_semantic_version(),
            },
            Err(error) => Self {
                held: Err(Rc::new(RefusedPrivateState {
                    reason: format!("{error:#}"),
                    wire,
                })),
                wire: None,
                absent: false,
                version: next_private_version(),
                policy_version: next_private_policy_version(),
                semantic_version: next_private_semantic_version(),
            },
        }
    }

    pub(super) fn is_null(&self) -> bool {
        self.absent
    }

    pub(super) fn version(&self) -> u64 {
        self.version
    }

    pub(super) fn policy_version(&self) -> u64 {
        self.policy_version
    }

    pub(super) fn semantic_version(&self) -> u64 {
        self.semantic_version
    }

    pub(super) fn admitted(&self) -> Result<()> {
        match &self.held {
            Ok(_) => Ok(()),
            Err(refused) => Err(anyhow::anyhow!("{}", refused.reason)),
        }
    }

    pub(super) fn shared(&self) -> Rc<T> {
        match &self.held {
            Ok(value) => Rc::clone(value),
            Err(_) => panic!("the {} was validated before desktop policy ran", T::NAME),
        }
    }

    pub(super) fn write(&mut self, value: T) {
        self.held = Ok(Rc::new(value));
        self.wire = None;
        self.absent = false;
        self.version = next_private_version();
        self.policy_version = next_private_policy_version();
        self.semantic_version = next_private_semantic_version();
    }

    /// Replaces the state without advancing [`Self::policy_version`] or
    /// [`Self::semantic_version`] when it was already materialized. Used for
    /// idle-lock and power timer bookkeeping that no validator, migration
    /// invariant, scene composition, or shell inventory reads.
    pub(super) fn write_keeping_policy_version(&mut self, value: T) {
        let was_absent = self.absent;
        self.held = Ok(Rc::new(value));
        self.wire = None;
        self.absent = false;
        self.version = next_private_version();
        if was_absent {
            self.policy_version = next_private_policy_version();
            self.semantic_version = next_private_semantic_version();
        }
    }

    /// Replaces the state while advancing [`Self::policy_version`] for scene
    /// composition, without advancing [`Self::semantic_version`] when already
    /// materialized. Used for idle clock ticks and FPS updates that never alter
    /// shell geometry or occlusion.
    pub(super) fn write_keeping_semantic_version(&mut self, value: T) {
        let was_absent = self.absent;
        self.held = Ok(Rc::new(value));
        self.wire = None;
        self.absent = false;
        self.version = next_private_version();
        self.policy_version = next_private_policy_version();
        if was_absent {
            self.semantic_version = next_private_semantic_version();
        }
    }

    #[cfg(test)]
    pub(super) fn edit_json(&mut self, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut wire = self.encode();
        edit(&mut wire);
        *self = Self::received(wire);
    }

    /// The JSON value this state crosses a boundary as: the one it arrived
    /// as, when it is kept and nothing has written the state since, and
    /// otherwise its typed value encoded.
    pub(super) fn encode(&self) -> serde_json::Value {
        if self.absent {
            return serde_json::Value::Null;
        }
        if let Some(wire) = &self.wire {
            return serde_json::Value::clone(wire);
        }
        match &self.held {
            Ok(value) => encode_private(&**value),
            Err(refused) => refused.wire.clone(),
        }
    }
}

impl<T: PrivateContents> Default for PrivateState<T> {
    fn default() -> Self {
        Self {
            held: Ok(Rc::new(T::default())),
            wire: None,
            absent: true,
            version: next_private_version(),
            policy_version: next_private_policy_version(),
            semantic_version: next_private_semantic_version(),
        }
    }
}

impl<T> Clone for PrivateState<T> {
    fn clone(&self) -> Self {
        Self {
            held: self.held.clone(),
            wire: self.wire.clone(),
            absent: self.absent,
            version: self.version,
            policy_version: self.policy_version,
            semantic_version: self.semantic_version,
        }
    }
}

impl<T: PartialEq> PartialEq for PrivateState<T> {
    fn eq(&self, other: &Self) -> bool {
        self.absent == other.absent
            && match (&self.held, &other.held) {
                (Ok(a), Ok(b)) => Rc::ptr_eq(a, b) || a == b,
                (Err(a), Err(b)) => a.wire == b.wire,
                _ => false,
            }
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for PrivateState<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.held, self.absent) {
            (_, true) => formatter.write_str("PrivateState::Absent"),
            (Ok(value), false) => formatter.debug_tuple("PrivateState").field(value).finish(),
            (Err(refused), false) => formatter
                .debug_tuple("PrivateState::Refused")
                .field(&refused.reason)
                .finish(),
        }
    }
}

impl<T: PrivateContents> From<serde_json::Value> for PrivateState<T> {
    fn from(wire: serde_json::Value) -> Self {
        Self::received(wire)
    }
}

/// A test reads and writes a private state as the JSON it crosses a boundary
/// as. Production code never serializes one implicitly.
#[cfg(test)]
impl<T: PrivateContents> Serialize for PrivateState<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.encode().serialize(serializer)
    }
}

#[cfg(test)]
impl<'de, T: PrivateContents> Deserialize<'de> for PrivateState<T> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        serde_json::Value::deserialize(deserializer).map(Self::received)
    }
}

#[cfg(test)]
impl<T: PrivateContents> PartialEq<serde_json::Value> for PrivateState<T> {
    fn eq(&self, other: &serde_json::Value) -> bool {
        self.encode() == *other
    }
}

#[cfg(test)]
impl<T: PrivateContents> PartialEq<PrivateState<T>> for serde_json::Value {
    fn eq(&self, other: &PrivateState<T>) -> bool {
        *self == other.encode()
    }
}

pub(super) fn decode_private<T: PrivateContents>(wire: &serde_json::Value) -> Result<T> {
    #[cfg(test)]
    count_transfer::<T>(|transfers| transfers.decodes += 1);
    T::deserialize(wire).with_context(|| format!("decode {}", T::NAME))
}

pub(super) fn encode_private<T: PrivateContents>(value: &T) -> serde_json::Value {
    #[cfg(test)]
    count_transfer::<T>(|transfers| transfers.encodes += 1);
    serde_json::to_value(value).unwrap_or_else(|error| panic!("serialize the {}: {error}", T::NAME))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PrivateTransfers {
    pub(super) encodes: usize,
    pub(super) decodes: usize,
}

#[cfg(test)]
thread_local! {
    static PRIVATE_TRANSFERS: RefCell<BTreeMap<&'static str, PrivateTransfers>> =
        const { RefCell::new(BTreeMap::new()) };
}

#[cfg(test)]
fn count_transfer<T: PrivateContents>(count: impl FnOnce(&mut PrivateTransfers)) {
    PRIVATE_TRANSFERS.with(|transfers| count(transfers.borrow_mut().entry(T::NAME).or_default()));
}

#[cfg(test)]
pub(super) fn take_private_transfers<T: PrivateContents>() -> PrivateTransfers {
    PRIVATE_TRANSFERS.with(|transfers| transfers.borrow_mut().remove(T::NAME).unwrap_or_default())
}

/// Desktop state combining the broker's `ProtocolDesktopState` (via `Deref`) with typed private
/// states; the inner protocol struct's two private fields always remain null.
#[derive(Clone, Debug)]
pub(crate) struct DesktopState {
    protocol: ProtocolDesktopState,
    pub(super) generation_state: PrivateState<GenerationState>,
    pub(super) persistent_state: PrivateState<PersistentState>,
    migration_protocol_rev: u64,
    scene_protocol_rev: u64,
}

impl PartialEq for DesktopState {
    fn eq(&self, other: &Self) -> bool {
        self.protocol == other.protocol
            && self.generation_state == other.generation_state
            && self.persistent_state == other.persistent_state
    }
}

impl std::ops::Deref for DesktopState {
    type Target = ProtocolDesktopState;

    fn deref(&self) -> &ProtocolDesktopState {
        &self.protocol
    }
}

impl std::ops::DerefMut for DesktopState {
    fn deref_mut(&mut self) -> &mut ProtocolDesktopState {
        let rev = next_protocol_revision();
        self.migration_protocol_rev = rev;
        self.scene_protocol_rev = rev;
        &mut self.protocol
    }
}

impl From<ProtocolDesktopState> for DesktopState {
    fn from(mut protocol: ProtocolDesktopState) -> Self {
        let generation_state = std::mem::take(&mut protocol.generation_state).into();
        let persistent_state = std::mem::take(&mut protocol.persistent_state).into();
        let rev = next_protocol_revision();
        Self {
            protocol,
            generation_state,
            persistent_state,
            migration_protocol_rev: rev,
            scene_protocol_rev: rev,
        }
    }
}

pub(super) fn keyboard_matches_ignoring_timestamp(
    a: &protocol::DesktopKeyboard,
    b: &protocol::DesktopKeyboard,
) -> bool {
    a.policy == b.policy
        && a.group == b.group
        && a.group_count == b.group_count
        && a.num_lock == b.num_lock
        && a.caps_lock == b.caps_lock
        && a.other_modifiers == b.other_modifiers
        && a.epoch == b.epoch
        && a.map_epoch == b.map_epoch
        && a.input_method == b.input_method
}

impl DesktopState {
    #[cfg(test)]
    pub(crate) fn into_protocol(self) -> ProtocolDesktopState {
        let mut protocol = self.protocol;
        protocol.generation_state = self.generation_state.encode();
        protocol.persistent_state = self.persistent_state.encode();
        protocol
    }

    /// The broker's part of the desktop alone: both private fields null.
    pub(super) fn public(&self) -> &ProtocolDesktopState {
        &self.protocol
    }

    pub(super) fn migration_protocol_revision(&self) -> u64 {
        self.migration_protocol_rev
    }

    pub(super) fn scene_protocol_revision(&self) -> u64 {
        self.scene_protocol_rev
    }

    /// Restores the migration protocol revision around pure scene composition
    /// passes that write only scene/background/GPU outputs.
    pub(super) fn restore_migration_protocol_revision(&mut self, rev: u64) {
        self.migration_protocol_rev = rev;
    }

    /// Updates only the pointer position without invalidating structural
    /// broker-state revisions; scene skip checks pointer hit targets directly.
    pub(super) fn set_pointer(&mut self, position: Point) {
        self.protocol.pointer = position;
    }

    /// Temporarily overrides `keyboard.other_modifiers` during a scoped key
    /// interpretation call and restores the broker's original value afterward
    /// without invalidating structural broker-state revisions.
    pub(super) fn set_keyboard_other_modifiers(&mut self, other_modifiers: bool) {
        self.protocol.keyboard.other_modifiers = other_modifiers;
    }

    /// Updates only the wake deadline without invalidating structural
    /// broker-state revisions.
    pub(super) fn set_wake_after_micros(&mut self, wake: Option<u64>) {
        self.protocol.wake_after_micros = wake;
    }

    /// Takes the wake deadline without invalidating structural broker-state
    /// revisions.
    pub(super) fn take_wake_after_micros(&mut self) -> Option<u64> {
        self.protocol.wake_after_micros.take()
    }

    /// Folds a clamped wake deadline into `wake_after_micros` without
    /// invalidating structural broker-state revisions.
    pub(super) fn request_wake_micros(&mut self, micros: u64) {
        let micros = micros.clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS);
        self.protocol.wake_after_micros = Some(
            self.protocol
                .wake_after_micros
                .map_or(micros, |asked| asked.min(micros)),
        );
    }

    /// Writes the cached per-request outputs of a skipped scene refresh
    /// without invalidating structural broker-state revisions.
    pub(super) fn apply_skipped_scene_outputs(
        &mut self,
        cursor: &[CursorSpan],
        effects: &CursorEffects,
        presentation: CursorPresentation,
        foreground: &[SolidSceneElement],
        decorative_overlay: &protocol::DecorativeOverlay,
        wake: Option<u64>,
    ) {
        self.protocol.appearance.cursor.clear();
        self.protocol.appearance.cursor.extend_from_slice(cursor);
        effects.write_into(&mut self.protocol.appearance);
        self.protocol.appearance.cursor_presentation = presentation;
        self.protocol.appearance.foreground.clear();
        self.protocol
            .appearance
            .foreground
            .extend_from_slice(foreground);
        self.protocol
            .appearance
            .decorative_overlay
            .clone_from(decorative_overlay);
        self.protocol.wake_after_micros = wake;
    }

    /// Mutates pure composition/output fields on `self.protocol` without
    /// invalidating structural broker-state revisions.
    pub(super) fn mutate_composition_outputs(
        &mut self,
        work: impl FnOnce(&mut ProtocolDesktopState),
    ) {
        work(&mut self.protocol);
    }

    /// Applies pointer and physical-activity facts from an incoming broker
    /// event without invalidating structural broker-state revisions.
    pub(super) fn apply_event_facts(&mut self, pointer: Option<Point>, input: bool) {
        write_event_facts(&mut self.protocol, pointer, input);
    }

    /// Applies broker `DesktopChanges`, advancing migration/scene revisions in
    /// O(1) strictly according to which fields the change set carries.
    pub(super) fn apply_broker_changes(&mut self, changes: DesktopChanges) -> Result<()> {
        let DesktopChanges {
            windows,
            repository_catalog_id,
            pointer: _,
            pointer_cursor,
            active_drag,
            activity_serial: _,
            activity_idle_micros: _,
            keyboard,
            input_routing,
            power,
            idle_inhibitors,
            outputs,
            displays,
            disabled_displays,
            display_change,
            remote_input,
            inlays,
            layer_surfaces,
            focused_layer_surface,
            desktop_tools,
            open_path_links,
            captures,
            clipboard_history,
            service_sockets,
            application_session_control,
            focused_window,
            target_geometry,
            theme_access,
            keyboard_hold,
            claimed_pointer_buttons,
            claimed_swipe_fingers,
            pointer_hold,
            pointer_borrowed,
            input_access,
            keyboard_delivery,
            keyboard_delivery_state,
            gpu_scene,
            output_colors,
            background_rgba,
            x_settings,
            x_resources,
            window_overlays,
            scene_plane,
            lock_screen,
            credential_prompt,
            held_desktop_frame,
            zoom_percent,
            zoom_anchor,
            unmagnified,
            observe_target_geometry,
            scene,
            scene_rasters,
            scene_id,
            scene_splice,
            scene_raster_splice,
            capture_scene,
            capture_scene_rasters,
            capture_scene_id,
            capture_scene_splice,
            capture_scene_raster_splice,
            capture_scene_plane,
            background,
            background_rasters,
            background_id,
            background_splice,
            background_raster_splice,
            persistent_state,
            prepared_executables,
            background_work_unavailable,
            cursor,
            cursor_swing,
            cursor_sleep,
            cursor_dizzy,
            cursor_comet,
            cursor_companion,
            foreground,
            decorative_overlay,
            cursor_presentation,
            wake_after_micros,
        } = &changes;
        let other_fields_changed = windows.is_some()
            || repository_catalog_id.is_some()
            || active_drag.is_some()
            || input_routing.is_some()
            || power.is_some()
            || idle_inhibitors.is_some()
            || outputs.is_some()
            || displays.is_some()
            || disabled_displays.is_some()
            || display_change.is_some()
            || remote_input.is_some()
            || inlays.is_some()
            || layer_surfaces.is_some()
            || focused_layer_surface.is_some()
            || desktop_tools.is_some()
            || open_path_links.is_some()
            || captures.is_some()
            || clipboard_history.is_some()
            || service_sockets.is_some()
            || application_session_control.is_some()
            || focused_window.is_some()
            || target_geometry.is_some()
            || theme_access.is_some()
            || keyboard_hold.is_some()
            || claimed_pointer_buttons.is_some()
            || claimed_swipe_fingers.is_some()
            || pointer_hold.is_some()
            || pointer_borrowed.is_some()
            || input_access.is_some()
            || keyboard_delivery.is_some()
            || keyboard_delivery_state.is_some()
            || gpu_scene.is_some()
            || output_colors.is_some()
            || background_rgba.is_some()
            || x_settings.is_some()
            || x_resources.is_some()
            || window_overlays.is_some()
            || scene_plane.is_some()
            || lock_screen.is_some()
            || credential_prompt.is_some()
            || held_desktop_frame.is_some()
            || zoom_percent.is_some()
            || zoom_anchor.is_some()
            || unmagnified.is_some()
            || observe_target_geometry.is_some()
            || scene.is_some()
            || scene_rasters.is_some()
            || scene_id.is_some()
            || scene_splice.is_some()
            || scene_raster_splice.is_some()
            || capture_scene.is_some()
            || capture_scene_rasters.is_some()
            || capture_scene_id.is_some()
            || capture_scene_splice.is_some()
            || capture_scene_raster_splice.is_some()
            || capture_scene_plane.is_some()
            || background.is_some()
            || background_rasters.is_some()
            || background_id.is_some()
            || background_splice.is_some()
            || background_raster_splice.is_some()
            || persistent_state.is_some()
            || prepared_executables.is_some()
            || background_work_unavailable.is_some()
            || cursor.is_some()
            || cursor_swing.is_some()
            || cursor_sleep.is_some()
            || cursor_dizzy.is_some()
            || cursor_comet.is_some()
            || cursor_companion.is_some()
            || foreground.is_some()
            || decorative_overlay.is_some()
            || cursor_presentation.is_some()
            || wake_after_micros.is_some();
        let keyboard_affects_migration = keyboard.as_ref().is_some_and(|kb| {
            kb.caps_lock != self.protocol.keyboard.caps_lock
                || kb.epoch != self.protocol.keyboard.epoch
        });
        let keyboard_affects_scene = keyboard
            .as_ref()
            .is_some_and(|kb| !keyboard_matches_ignoring_timestamp(&self.protocol.keyboard, kb));
        let bumps_migration = other_fields_changed || keyboard_affects_migration;
        let bumps_scene =
            other_fields_changed || pointer_cursor.is_some() || keyboard_affects_scene;
        changes.write_request_into(&mut self.protocol)?;
        if bumps_migration {
            self.migration_protocol_rev = next_protocol_revision();
        }
        if bumps_scene {
            self.scene_protocol_rev = next_protocol_revision();
        }
        Ok(())
    }

    /// [`ProtocolDesktopState::for_generation`], keeping the typed private
    /// states it shares rather than copying them.
    pub(super) fn for_generation(&self) -> Self {
        Self {
            protocol: self.protocol.for_generation(),
            generation_state: self.generation_state.clone(),
            persistent_state: self.persistent_state.clone(),
            migration_protocol_rev: self.migration_protocol_rev,
            scene_protocol_rev: self.scene_protocol_rev,
        }
    }
}

#[cfg(test)]
impl Serialize for DesktopState {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.clone().into_protocol().serialize(serializer)
    }
}

#[cfg(test)]
impl<'de> Deserialize<'de> for DesktopState {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        ProtocolDesktopState::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BrokerRequest {
    Hello {
        api_version: u32,
        session_home: String,
        session_user: String,
        seeddesk_checkout: Option<Vec<u8>>,
    },
    Restore {
        state: DesktopState,
        repository_catalog: Option<protocol::RepositoryCatalog>,
    },
    Key {
        state: DesktopState,
        key: KeyPress,
        source: KeyInputSource,
    },
    Event {
        state: DesktopState,
        event: DesktopEvent,
    },
}

impl From<protocol::BrokerRequest> for BrokerRequest {
    fn from(request: protocol::BrokerRequest) -> Self {
        match request {
            protocol::BrokerRequest::Hello {
                api_version,
                session_home,
                session_user,
                seeddesk_checkout,
            } => Self::Hello {
                api_version,
                session_home,
                session_user,
                seeddesk_checkout,
            },
            protocol::BrokerRequest::Restore {
                state,
                repository_catalog,
            } => Self::Restore {
                state: state.into(),
                repository_catalog,
            },
            protocol::BrokerRequest::Key { state, key, source } => Self::Key {
                state: state.into(),
                key,
                source,
            },
            protocol::BrokerRequest::Event { state, event } => Self::Event {
                state: state.into(),
                event,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DesktopResponse {
    Hello {
        manifest: GenerationManifest,
    },
    Restored {
        state: DesktopState,
    },
    Key {
        state: DesktopState,
        action: DesktopAction,
        consumed: bool,
        samples: Vec<GenerationSample>,
    },
    Updated {
        state: DesktopState,
        action: DesktopAction,
        samples: Vec<GenerationSample>,
    },
    Rejected {
        reason: String,
    },
}

/// Written back on skipped-compose responses alongside the cursor because omitting them withdraws
/// active effects.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct CursorEffects {
    swing: Option<seeddesk_core::desktop_protocol::CursorSwing>,
    sleep: Option<seeddesk_core::desktop_protocol::CursorSleep>,
    dizzy: Option<seeddesk_core::desktop_protocol::CursorDizzy>,
    comet: Option<seeddesk_core::desktop_protocol::CursorComet>,
    companion: Option<seeddesk_core::desktop_protocol::CursorCompanion>,
}

impl CursorEffects {
    pub(super) fn of(appearance: &seeddesk_core::desktop_protocol::DesktopAppearance) -> Self {
        Self {
            swing: appearance.cursor_swing.clone(),
            sleep: appearance.cursor_sleep,
            dizzy: appearance.cursor_dizzy,
            comet: appearance.cursor_comet,
            companion: appearance.cursor_companion,
        }
    }

    fn write_into(&self, appearance: &mut seeddesk_core::desktop_protocol::DesktopAppearance) {
        appearance.cursor_swing.clone_from(&self.swing);
        appearance.cursor_sleep = self.sleep;
        appearance.cursor_dizzy = self.dizzy;
        appearance.cursor_comet = self.comet;
        appearance.cursor_companion = self.companion;
    }
}
