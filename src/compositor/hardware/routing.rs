//! Broker-owned source holds and destination continuity. No feature policy.

#[path = "eligible_keys.rs"]
mod eligible_keys;

use super::*;
use crate::desktop_protocol::{
    InputRoutingAction, InputRoutingEvent, KeyDescription, KeyDescriptionsEvent, KeyInputLease,
    KeyInputTarget, KeyLegend, ShellInputPolicy, VirtualKeyInput, VirtualKeyOrigin,
    MAX_VIRTUAL_KEY_SOURCES,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum NativeKeySource {
    Physical,
    Virtual(u64),
    Remote(u64),
}

#[derive(Default)]
pub(super) struct InputRouting {
    pub(super) epoch: u64,
    pub(super) touch: super::hardware_touch::TouchRouting,
    fingerprint: Option<RoutingFingerprint>,
    pub(super) physical: HashSet<Keycode>,
    // Normal physical seat delivery follows keyboard focus. Virtual callers
    // additionally validate their fixed lease before using this seat union.
    native: eligible_keys::EligibleKeys<NativeKeySource, ()>,
    native_modifiers: Option<NativeModifiers>,
    native_route: Option<wayland_keyboard_delivery::DeliveryRoute>,
    sources: BTreeMap<u64, VirtualSource>,
    pub(super) shell: ShellInputPolicy,
    description_codes: Vec<u32>,
    description_signature: Option<DescriptionSignature>,
    /// The keymap last extended to type inserted characters, and the client
    /// it went to, so the next insertion there keeps its symbols in place.
    pub(super) inserted_text: Option<(ClientId, super::input_text::TextMap)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RoutingFingerprint {
    target: Option<KeyInputTarget>,
    locked: bool,
    exclusive: bool,
    generation: u32,
    keyboard_epoch: u64,
    delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
}

/// A modifier notification belongs to its actual protocol listener. A grab
/// can end or be replaced without changing the retained public window target.
#[derive(PartialEq)]
struct NativeModifiers {
    state: ModifiersState,
    surface: Option<WlSurface>,
    grab: Option<Serial>,
}

impl NativeModifiers {
    fn current(
        keyboard: &smithay::input::keyboard::KeyboardHandle<WaylandState>,
        focus: Option<&KeyboardFocusTarget>,
    ) -> Self {
        Self {
            state: keyboard.modifier_state(),
            surface: focus.map(|target| target.surface().clone()),
            grab: keyboard.with_grab(|serial, _| serial),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DescriptionSignature {
    keyboard_epoch: u64,
    group: u32,
    shift: bool,
    level_three: bool,
    caps_lock: bool,
    num_lock: bool,
    control: bool,
    alt: bool,
    logo: bool,
}

struct VirtualSource {
    lease: KeyInputLease,
    origin: VirtualKeyOrigin,
    delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
    keys: HashSet<Keycode>,
}

impl InputRouting {
    pub(super) fn clear_native(&mut self) {
        self.native = Default::default();
        self.native_modifiers = None;
        self.native_route = None;
    }

    /// Retire delivery ownership whose destination has already ended, without
    /// sending a release to another target or changing processed XKB holds.
    pub(super) fn forget_native_key(&mut self, source: NativeKeySource, key: Keycode) -> bool {
        matches!(
            self.native.release(source, key.raw()),
            eligible_keys::Release::Last(())
        )
    }

    pub(super) fn virtual_holds(&self, key: Keycode) -> bool {
        self.sources
            .values()
            .any(|source| source.keys.contains(&key))
    }

    pub(super) fn physical_transition(&mut self, key: Keycode, state: KeyState) -> bool {
        let before = self.physical.contains(&key) || self.virtual_holds(key);
        match state {
            KeyState::Pressed => {
                self.physical.insert(key);
            }
            KeyState::Released => {
                self.physical.remove(&key);
            }
        }
        let after = self.physical.contains(&key) || self.virtual_holds(key);
        before != after
    }
}

impl Runtime {
    /// The accepted XKB union, independent of raw requests and native policy.
    pub(super) fn processed_key_held(&self, key: Keycode) -> bool {
        self.input_routing.physical.contains(&key)
            || self.input_routing.virtual_holds(key)
            || self.input_stream_holds_key(key)
    }

    /// Accepted local text input takes precedence over retained native focus;
    /// naming this lease never changes the seat focus.
    fn live_key_target(&self) -> Option<KeyInputTarget> {
        if self.input_suspended {
            return None;
        }
        if self.wayland.input_method.local.is_none()
            && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
        {
            if let Some(focus) = self.wayland.keyboard.current_focus() {
                return self
                    .wayland
                    .windows
                    .iter()
                    .find(|window| window.draws(focus.surface()))
                    .map(|window| KeyInputTarget::Window {
                        window: window.id,
                        client_connection: window.client_connection,
                    });
            }
        }
        Some(KeyInputTarget::Generation)
    }

    pub(super) fn refresh_input_routing(&mut self) {
        self.reconcile_native_delivery();
        let target = self.live_key_target();
        let fingerprint = RoutingFingerprint {
            target,
            locked: self.wayland.desktop_appearance.lock_screen,
            exclusive: self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive,
            generation: self.wayland.desktop.pid(),
            keyboard_epoch: self.wayland.desktop_keyboard.epoch,
            delivery: self.wayland.delivery_route(),
        };
        if self.input_routing.fingerprint == Some(fingerprint) {
            return;
        }
        if matches!(target, Some(KeyInputTarget::Window { .. })) {
            // Keep retired engine press markers so stale Ups never reach the client without
            // blocking new presses.
            let retired = self
                .wayland
                .input_method
                .routed_keys
                .iter()
                .copied()
                .filter(|key| {
                    self.input_routing
                        .forget_native_key(NativeKeySource::Physical, *key)
                })
                .collect::<Vec<_>>();
            for key in retired {
                self.wayland.keyboard.forget_forwarded_key(key);
                self.wayland.note_delivery_key(key, KeyState::Released);
            }
        }
        self.release_all_virtual_keys();
        self.input_routing.epoch = self
            .input_routing
            .epoch
            .checked_add(1)
            .expect("input routing epoch exhausted");
        self.input_routing.fingerprint = Some(fingerprint);
        self.wayland.desktop_input_routing.keyboard_target = target.map(|target| KeyInputLease {
            target,
            epoch: self.input_routing.epoch,
            keyboard_epoch: self.wayland.desktop_keyboard.epoch,
        });
    }

    /// Observe target and capture lifetime changes even while the generation
    /// cannot answer. The existing fingerprint compares only fixed facts;
    /// unchanged observations publish nothing and retain physical seat holds.
    pub(super) fn refresh_delivery_routing(&mut self) {
        self.refresh_input_routing();
    }

    /// Call before changing seat focus, keymap, or session ownership so releases use the old focus.
    pub(super) fn retire_virtual_input(&mut self) {
        self.release_all_virtual_keys();
        self.input_routing.fingerprint = None;
        self.input_routing.description_signature = None;
        self.wayland.desktop_input_routing.keyboard_target = None;
    }

    fn release_all_virtual_keys(&mut self) {
        let sources = self
            .input_routing
            .sources
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for source in sources {
            self.release_virtual_source(source);
        }
    }

    fn release_virtual_source(&mut self, source: u64) {
        if let Some(input) = self.take_virtual_source(source) {
            self.dispatch_desktop_event(DesktopEvent::InputRouting { input });
        }
    }

    fn take_virtual_source(&mut self, source: u64) -> Option<InputRoutingEvent> {
        self.reconcile_native_delivery();
        let held = self.input_routing.sources.remove(&source)?;
        // Non-modifiers go up before modifiers, without depending on hash order.
        let mut keys = held.keys.into_iter().collect::<Vec<_>>();
        keys.sort_by_key(|key| {
            (
                matches!(
                    key.raw().saturating_sub(8),
                    29 | 97 | 42 | 54 | 56 | 100 | 125 | 126
                ),
                key.raw(),
            )
        });
        let mut modifiers_changed = false;
        for key in keys {
            if !self.processed_key_held(key) {
                let (_, changed, _) = self.translate_virtual_key(key, KeyState::Released);
                modifiers_changed |= changed;
                if matches!(held.lease.target, KeyInputTarget::Window { .. }) {
                    self.forward_virtual_native(
                        source,
                        held.lease,
                        key,
                        KeyState::Released,
                        changed,
                    );
                }
            } else if matches!(held.lease.target, KeyInputTarget::Window { .. }) {
                self.forward_virtual_native(source, held.lease, key, KeyState::Released, false);
            }
        }
        // Normally the per-code cleanup above removed every eligible hold. A
        // source retirement also closes any delivery bookkeeping left without
        // a processed key; balances still use this source's original lease.
        let orphaned = self
            .input_routing
            .native
            .retire_source(NativeKeySource::Virtual(source));
        for (code, ()) in orphaned {
            if self.virtual_native_target_current(held.lease) {
                let _ = self.deliver_eligible_key(
                    Keycode::new(code),
                    KeyState::Released,
                    0,
                    false,
                    None,
                );
            } else {
                self.wayland
                    .keyboard
                    .forget_forwarded_key(Keycode::new(code));
                self.wayland
                    .note_delivery_key(Keycode::new(code), KeyState::Released);
            }
        }
        self.forward_native_modifiers(modifiers_changed);
        Some(InputRoutingEvent::VirtualSourceEnded {
            source,
            origin: held.origin,
            target: held.lease,
        })
    }

    /// Called synchronously after the existing remote authority removes its
    /// grant, before notifying the generation. No second grant registry lives here.
    pub(super) fn cancel_virtual_origin(&mut self, input: u64) {
        let sources = self
            .input_routing
            .sources
            .iter()
            .filter_map(|(source, held)| {
                (held.origin == VirtualKeyOrigin::Remote { input }).then_some(*source)
            })
            .collect::<Vec<_>>();
        for source in sources {
            self.release_virtual_source(source);
        }
    }

    fn virtual_origin_admissible(&self, origin: VirtualKeyOrigin) -> bool {
        match origin {
            VirtualKeyOrigin::Local => true,
            VirtualKeyOrigin::Remote { input } => self.input_stream_current(input),
        }
    }

    pub(super) fn configure_shell_input(&mut self, policy: ShellInputPolicy) -> Result<()> {
        policy.validate()?;
        self.cancel_withdrawn_touches(&policy);
        self.cancel_withdrawn_tablets(&policy);
        self.input_routing.shell = policy;
        Ok(())
    }

    pub(super) fn handle_input_routing(&mut self, input: InputRoutingAction) -> Result<()> {
        input.validate()?;
        self.refresh_input_routing();
        match input {
            InputRoutingAction::DescribeKeys { request, codes } => {
                self.input_routing.description_codes = codes;
                self.publish_key_descriptions(Some(request));
            }
            InputRoutingAction::InsertText { text, target } => {
                ensure!(
                    target.is_current(self.wayland.desktop_input_routing.keyboard_target)
                        && self.live_key_target() == Some(target.target)
                        && self.wayland.desktop_keyboard.epoch == target.keyboard_epoch,
                    "The window that was being typed into changed. Choose the character again."
                );
                self.insert_text(&text)?;
            }
            action => {
                if let InputRoutingAction::VirtualKey { input } = &action {
                    self.validate_virtual_destination(input)?;
                }
                self.queue_desktop_work(DesktopWork::VirtualInput {
                    action,
                    target: self.wayland.desktop_input_routing.keyboard_target,
                    epoch: self.desktop_work.key_epoch,
                });
            }
        }
        Ok(())
    }

    fn validate_virtual_destination(&self, input: &VirtualKeyInput) -> Result<()> {
        ensure!(
            self.virtual_origin_admissible(input.origin),
            "The remote input grant is no longer available."
        );
        ensure!(
            input
                .target
                .is_current(self.wayland.desktop_input_routing.keyboard_target)
                && self.live_key_target() == Some(input.target.target)
                && self.wayland.desktop_keyboard.epoch == input.target.keyboard_epoch,
            "The typing destination changed. Press the key again."
        );
        if let Some(source) = self.input_routing.sources.get(&input.source) {
            ensure!(
                source.lease == input.target
                    && source.origin == input.origin
                    && source.delivery == self.wayland.delivery_route(),
                "The typing source changed."
            );
        }
        if input.state == ShortcutKeyState::Pressed {
            ensure!(
                self.input_routing.sources.contains_key(&input.source)
                    || self.input_routing.sources.len() < MAX_VIRTUAL_KEY_SOURCES,
                "Too many on-screen input sources are held."
            );
        }
        Ok(())
    }

    pub(super) fn virtual_key_source_current(
        &self,
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
    ) -> bool {
        self.virtual_origin_admissible(origin)
            && target.is_current(self.wayland.desktop_input_routing.keyboard_target)
            && self.live_key_target() == Some(target.target)
            && self.wayland.desktop_keyboard.epoch == target.keyboard_epoch
            && self.input_routing.sources.get(&source).is_some_and(|held| {
                held.lease == target
                    && held.origin == origin
                    && held.delivery == self.wayland.delivery_route()
            })
    }

    /// Translation and normal cleanup are FIFO with physical keys and policy
    /// decisions. Session/focus/grant retirement remains synchronous and fences
    /// this queued work before it can recreate a retired hold.
    pub(super) fn begin_virtual_input(
        &mut self,
        action: InputRoutingAction,
        target: Option<KeyInputLease>,
        epoch: u64,
        receipt: Option<u64>,
    ) {
        self.refresh_input_routing();
        if epoch != self.desktop_work.key_epoch
            || target != self.wayland.desktop_input_routing.keyboard_target
        {
            self.finish_input_work(receipt, false);
            return;
        }
        match action {
            InputRoutingAction::VirtualKey { input } => {
                if self.validate_virtual_destination(&input).is_err() {
                    self.finish_input_work(receipt, false);
                    return;
                }
                match self.virtual_key(input) {
                    Ok(Some((key, decision))) => {
                        if !self.virtual_key_source_current(
                            input.source,
                            input.origin,
                            input.target,
                        ) || !self.desktop_generation_askable()
                        {
                            self.release_virtual_source(input.source);
                            self.finish_input_work(receipt, false);
                        } else if matches!(input.target.target, KeyInputTarget::Window { .. }) {
                            // An owned Up balances native delivery immediately;
                            // its normal generation callback still completes the
                            // source even if another source holds the same code.
                            let decision = self.begin_virtual_key_decision(decision);
                            self.send_desktop_key(key, decision, receipt);
                        } else {
                            self.send_virtual_callback(
                                InputRoutingEvent::VirtualKey {
                                    source: input.source,
                                    origin: input.origin,
                                    target: input.target,
                                    key,
                                },
                                receipt,
                            );
                        }
                    }
                    Ok(None) => self.finish_input_work(receipt, true),
                    Err(_) => self.finish_input_work(receipt, false),
                }
            }
            InputRoutingAction::ReleaseVirtualKeys { source } => {
                if let Some(event) = self.take_virtual_source(source) {
                    self.send_virtual_callback(event, receipt);
                } else {
                    self.finish_input_work(receipt, true);
                }
            }
            InputRoutingAction::DescribeKeys { .. } | InputRoutingAction::InsertText { .. } => {
                unreachable!("queries and insertions are not source work")
            }
        }
        self.publish_key_descriptions(None);
    }

    fn send_virtual_callback(&mut self, input: InputRoutingEvent, receipt: Option<u64>) {
        let event = DesktopEvent::InputRouting { input };
        #[cfg(test)]
        if let Some(events) = &mut self.headless_input_events {
            if let Some(fact) = headless::input_probe::InputAdmission::observe(&event) {
                assert!(
                    events.len() < generation_stream::MAX_QUEUED_DESKTOP_WORK,
                    "headless input-event observation overflowed"
                );
                events.push(fact);
            }
        }
        if self.desktop_generation_askable() {
            self.send_desktop_event(event, None, false, Vec::new(), receipt, Default::default());
        } else {
            self.finish_input_work(receipt, false);
        }
    }

    fn virtual_key(&mut self, input: VirtualKeyInput) -> Result<Option<(KeyPress, KeyDecision)>> {
        let key = Keycode::new(input.code + 8);
        let delivery = self.wayland.delivery_route();
        let before = self.processed_key_held(key);
        match input.state {
            ShortcutKeyState::Pressed => {
                ensure!(
                    self.input_routing.sources.contains_key(&input.source)
                        || self.input_routing.sources.len() < MAX_VIRTUAL_KEY_SOURCES,
                    "Too many on-screen input sources are held."
                );
                let source = self
                    .input_routing
                    .sources
                    .entry(input.source)
                    .or_insert_with(|| VirtualSource {
                        lease: input.target,
                        origin: input.origin,
                        delivery,
                        keys: HashSet::new(),
                    });
                if !source.keys.insert(key) {
                    return Ok(None);
                }
            }
            ShortcutKeyState::Released => {
                let Some(source) = self.input_routing.sources.get_mut(&input.source) else {
                    return Ok(None);
                };
                if !source.keys.remove(&key) {
                    return Ok(None);
                }
                // Keep the immutable binding through the explicit callback and
                // the later cleanup, including closed taps queued in one burst.
            }
        }
        let after = self.processed_key_held(key);
        let state = if input.state == ShortcutKeyState::Pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let modifiers_before = self.wayland.keyboard.modifier_state();
        let (mut key, changed, modifier) = if before != after {
            self.translate_virtual_key(key, state)
        } else {
            let (key, modifier) = self.current_key_translation(key, state).unwrap();
            (key, false, modifier)
        };
        key.remote = matches!(input.origin, VirtualKeyOrigin::Remote { .. });
        let decision = KeyDecision::virtual_key(
            input,
            modifiers_before,
            self.wayland.keyboard.modifier_state(),
            changed,
            modifier,
            self.desktop_work.key_epoch,
        );
        Ok(Some((key, decision)))
    }

    /// Native transport probe only: supply a deterministic generation policy
    /// answer to the real common decision path. This neither authorizes a
    /// generation model token nor claims keyboard UI/shortcut coverage.
    #[cfg(test)]
    pub(super) fn headless_virtual_key_policy(
        &mut self,
        input: VirtualKeyInput,
        consumed: bool,
    ) -> Result<()> {
        input.validate()?;
        self.refresh_input_routing();
        self.validate_virtual_destination(&input)?;
        if let Some((_, decision)) = self.virtual_key(input)? {
            let before = self.wayland.desktop_snapshot();
            ensure!(
                self.finish_key_decision(
                    &before,
                    decision,
                    Ok(GenerationAnswer::Key {
                        state: before.clone(),
                        action: DesktopAction::None,
                        consumed,
                    }),
                    &mut Default::default(),
                ),
                "the native transport policy answer was not applied"
            );
        }
        Ok(())
    }

    /// Admits only sources the caller has already authorized. The source union
    /// here is native delivery, independent of the accepted XKB source union.
    pub(super) fn forward_eligible_key(
        &mut self,
        source: NativeKeySource,
        code: Keycode,
        state: KeyState,
        time: u32,
        mods_changed: bool,
        modifiers_before: Option<ModifiersState>,
    ) -> Option<(Serial, Option<KeyboardFocusTarget>)> {
        self.reconcile_native_delivery();
        let forward = match state {
            KeyState::Pressed => {
                self.input_routing.native.press(source, code.raw(), ())
                    == eligible_keys::Press::First
            }
            KeyState::Released => matches!(
                self.input_routing.native.release(source, code.raw()),
                eligible_keys::Release::Last(())
            ),
        };
        if !forward {
            if state == KeyState::Released {
                self.forward_native_modifiers(mods_changed);
            }
            return None;
        }
        Some(self.deliver_eligible_key(code, state, time, mods_changed, modifiers_before))
    }

    /// The caller has already removed this source's authority and processed
    /// holds. Balance only its last eligible native holds, never another source.
    pub(super) fn retire_native_key_source(&mut self, source: NativeKeySource) {
        self.reconcile_native_delivery();
        for (code, ()) in self.input_routing.native.retire_source(source) {
            self.deliver_eligible_key(Keycode::new(code), KeyState::Released, 0, false, None);
        }
    }

    /// Grant removal can end both direct and generation-origin sources. A
    /// preceding virtual cleanup may already have applied the last XKB Up.
    pub(super) fn retire_processed_remote_keys(&mut self, keys: &BTreeSet<u32>) -> bool {
        let pressed = self.wayland.keyboard.pressed_keys();
        let mut modifiers_changed = false;
        for &code in keys {
            let key = Keycode::new(code + 8);
            if !self.processed_key_held(key) && pressed.contains(&key) {
                let (_, changed, _) = self.translate_virtual_key(key, KeyState::Released);
                modifiers_changed |= changed;
            }
        }
        modifiers_changed
    }

    /// Capture teardown has already balanced its old client and forgotten the
    /// corresponding Smithay forwarded keys. Keep only delivery that still
    /// exists; physical raw/processed holds and normal seat focus stay intact.
    fn reconcile_native_delivery(&mut self) {
        self.wayland.refresh_keyboard_delivery();
        let route = self.wayland.delivery_route();
        if self.input_routing.native_route != route {
            let keyboard = &self.wayland.keyboard;
            self.input_routing
                .native
                .retain_keys(|code| keyboard.is_key_forwarded(Keycode::new(code)));
            self.input_routing.native_modifiers = None;
            self.input_routing.native_route = route;
        }
    }

    /// A processed source can end a modifier without owning a native key Up.
    /// Send that accepted change through the current grab once, with no key or
    /// physical intent. An actual key delivery may already have published it.
    pub(super) fn forward_native_modifiers(&mut self, changed: bool) {
        self.reconcile_native_delivery();
        if !changed {
            return;
        }
        let keyboard = self.wayland.keyboard.clone();
        let focus = keyboard.current_focus();
        let current = NativeModifiers::current(&keyboard, focus.as_ref());
        if self.input_routing.native_modifiers.as_ref() != Some(&current) {
            let modifiers = current.state;
            self.input_routing.native_modifiers = Some(current);
            keyboard.modifiers_forward(&mut self.wayland, modifiers, SERIAL_COUNTER.next_serial());
        }
    }

    /// Called only after the eligible union produces an actual Down/Up.
    fn deliver_eligible_key(
        &mut self,
        code: Keycode,
        state: KeyState,
        time: u32,
        mods_changed: bool,
        modifiers_before: Option<ModifiersState>,
    ) -> (Serial, Option<KeyboardFocusTarget>) {
        let keyboard = self.wayland.keyboard.clone();
        let target = keyboard.current_focus();
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(before) =
            modifiers_before.filter(|_| self.wayland.keyboard_delivery.modifiers_need_sync)
        {
            self.wayland.keyboard_delivery.modifiers_need_sync = false;
            // Restore the admitted physical key's preceding state through the
            // current grab before its key; ordinary key changes remain after it.
            keyboard.modifiers_forward(&mut self.wayland, before, serial);
            let mut restored = NativeModifiers::current(&keyboard, target.as_ref());
            restored.state = before;
            self.input_routing.native_modifiers = Some(restored);
        }
        let current = NativeModifiers::current(&keyboard, target.as_ref());
        // The XKB change may have belonged to an intercepted source. The first
        // eligible delivery still owes its current accepted modifiers, once;
        // ordinary unchanged-key traffic does not send extra modifier events.
        let mods_changed =
            mods_changed || self.input_routing.native_modifiers.as_ref() != Some(&current);
        self.input_routing.native_modifiers = Some(current);
        // The client the key reaches records it as it arrives; a key an input
        // method's grab takes, or no client hears, opens no menu.
        forget_seat_press(&self.wayland.seat, key_press_source(state));
        keyboard.input_forward(&mut self.wayland, code, state, serial, time, mods_changed);
        self.wayland.note_delivery_key(code, state);
        (serial, target)
    }

    fn virtual_native_target_current(&self, lease: KeyInputLease) -> bool {
        matches!(lease.target, KeyInputTarget::Window { .. })
            && lease.is_current(self.wayland.desktop_input_routing.keyboard_target)
            && self.live_key_target() == Some(lease.target)
            && self.wayland.desktop_keyboard.epoch == lease.keyboard_epoch
    }

    pub(super) fn forward_virtual_native(
        &mut self,
        source: u64,
        lease: KeyInputLease,
        code: Keycode,
        state: KeyState,
        mods_changed: bool,
    ) {
        if self.virtual_native_target_current(lease) {
            // This never mints physical activity or a physical user-intent receipt.
            let _ = self.forward_eligible_key(
                NativeKeySource::Virtual(source),
                code,
                state,
                0,
                mods_changed,
                None,
            );
        } else if state == KeyState::Released {
            // Forget last delivery owner without sending a stale release to new focus.
            if self
                .input_routing
                .forget_native_key(NativeKeySource::Virtual(source), code)
            {
                self.wayland.keyboard.forget_forwarded_key(code);
                self.wayland.note_delivery_key(code, KeyState::Released);
            }
        }
    }

    /// Describes a source transition that leaves the effective key held state
    /// unchanged. Reading the accepted state must not apply a second XKB press
    /// or release, toggle a lock, or change native client bookkeeping.
    pub(super) fn current_key_translation(
        &mut self,
        code: Keycode,
        state: KeyState,
    ) -> Option<(KeyPress, bool)> {
        let evdev_code = code.raw().checked_sub(8)?;
        let keyboard = self.wayland.keyboard.clone();
        let mods = keyboard.modifier_state();
        Some(keyboard.with_xkb_state(&mut self.wayland, |context| {
            let xkb = context.xkb().lock().unwrap();
            // SAFETY: the borrowed state and symbol never escape this owning
            // guard; only plain translated facts leave the closure.
            let symbol = unsafe { xkb.state() }.key_get_one_sym(code);
            (
                KeyPress {
                    press_serial: 0,
                    physical_modifiers: None,
                    remote: false,
                    other_modifiers: mods.iso_level3_shift || mods.iso_level5_shift,
                    modifiers: ShortcutModifiers {
                        ctrl: mods.ctrl,
                        alt: mods.alt,
                        shift: mods.shift,
                        logo: mods.logo,
                    },
                    evdev_code,
                    keysym: symbol.raw(),
                    state: if state == KeyState::Pressed {
                        ShortcutKeyState::Pressed
                    } else {
                        ShortcutKeyState::Released
                    },
                    broker_owned: false,
                    text: symbol.key_char().filter(|c| !c.is_control()),
                },
                symbol.is_modifier_key(),
            )
        }))
    }

    fn translate_virtual_key(&mut self, code: Keycode, state: KeyState) -> (KeyPress, bool, bool) {
        let keyboard = self.wayland.keyboard.clone();
        let mut modifier = false;
        let (key, changed) =
            keyboard.input_intercept(&mut self.wayland, code, state, |wayland, mods, symbol| {
                if wayland.desktop_keyboard.group != mods.serialized.layout_effective {
                    wayland.desktop_keyboard.epoch = wayland
                        .desktop_keyboard
                        .epoch
                        .checked_add(1)
                        .expect("keyboard lifetime exhausted");
                }
                wayland.desktop_keyboard.group = mods.serialized.layout_effective;
                wayland.desktop_keyboard.num_lock = mods.num_lock;
                wayland.desktop_keyboard.caps_lock = mods.caps_lock;
                wayland.desktop_keyboard.other_modifiers =
                    mods.iso_level3_shift || mods.iso_level5_shift;
                modifier = symbol.modified_sym().is_modifier_key();
                KeyPress {
                    press_serial: 0,
                    physical_modifiers: None,
                    remote: false,
                    other_modifiers: mods.iso_level3_shift || mods.iso_level5_shift,
                    modifiers: ShortcutModifiers {
                        ctrl: mods.ctrl,
                        alt: mods.alt,
                        shift: mods.shift,
                        logo: mods.logo,
                    },
                    evdev_code: code.raw() - 8,
                    keysym: symbol.modified_sym().raw(),
                    state: if state == KeyState::Pressed {
                        ShortcutKeyState::Pressed
                    } else {
                        ShortcutKeyState::Released
                    },
                    broker_owned: false,
                    text: symbol.modified_sym().key_char().filter(|c| !c.is_control()),
                }
            });
        (key, changed, modifier)
    }

    pub(super) fn publish_key_descriptions(&mut self, request: Option<u64>) {
        let keyboard = self.wayland.keyboard.clone();
        let mods = keyboard.modifier_state();
        let signature = DescriptionSignature {
            keyboard_epoch: self.wayland.desktop_keyboard.epoch,
            group: mods.serialized.layout_effective,
            shift: mods.shift,
            level_three: mods.iso_level3_shift,
            caps_lock: mods.caps_lock,
            num_lock: mods.num_lock,
            control: mods.ctrl,
            alt: mods.alt,
            logo: mods.logo,
        };
        if request.is_none()
            && (self.input_routing.description_codes.is_empty()
                || self.input_routing.description_signature == Some(signature))
        {
            return;
        }
        self.input_routing.description_signature = Some(signature);
        let codes = &self.input_routing.description_codes;
        let keys = keyboard.with_xkb_state(&mut self.wayland, |context| {
            let xkb = context.xkb().lock().unwrap();
            // SAFETY: every reference and probe is dropped inside the mutex
            // guard; no XKB reference count escapes the owning thread.
            let map = unsafe { xkb.keymap() };
            let mask = |name| {
                let index = map.mod_get_index(name);
                if index < 32 {
                    1_u32 << index
                } else {
                    0
                }
            };
            let shift = mask("Shift");
            let altgr = mask(smithay::input::keyboard::xkb::MOD_NAME_ISO_LEVEL3_SHIFT);
            let probes = [0, shift, altgr, shift | altgr].map(|depressed| {
                let mut state = smithay::input::keyboard::xkb::State::new(map);
                state.update_mask(
                    depressed,
                    0,
                    mods.serialized.locked,
                    0,
                    0,
                    mods.serialized.layout_effective,
                );
                state
            });
            codes
                .iter()
                .map(|code| {
                    let key = Keycode::new(*code + 8);
                    let legend = |index: usize| {
                        let symbol = probes[index].key_get_one_sym(key);
                        KeyLegend {
                            keysym: symbol.raw(),
                            symbol_name: smithay::input::keyboard::xkb::keysym_get_name(symbol),
                            text: probes[index]
                                .key_get_utf8(key)
                                .chars()
                                .filter(|c| !c.is_control())
                                .collect(),
                        }
                    };
                    let third = altgr != 0
                        && !map
                            .key_get_syms_by_level(key, mods.serialized.layout_effective, 2)
                            .is_empty();
                    KeyDescription {
                        code: *code,
                        base: legend(0),
                        shift: legend(1),
                        level_three: third.then(|| legend(2)),
                        shift_level_three: third.then(|| legend(3)),
                    }
                })
                .collect()
        });
        let descriptions = KeyDescriptionsEvent {
            request,
            keyboard_epoch: signature.keyboard_epoch,
            group: signature.group,
            shift: signature.shift,
            level_three: signature.level_three,
            caps_lock: signature.caps_lock,
            num_lock: signature.num_lock,
            control: signature.control,
            alt: signature.alt,
            logo: signature.logo,
            keys,
        };
        if descriptions.validate().is_ok() {
            self.dispatch_desktop_event(DesktopEvent::InputRouting {
                input: InputRoutingEvent::KeyDescriptions { descriptions },
            });
        }
    }
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
