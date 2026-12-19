//! Manual shell keyboard policy. This model owns no text, keymap or focus.
//! Its process-local holds cannot migrate into a replacement generation.
use super::*;
use seeddesk_core::desktop_protocol::{
    InputRoutingAction, KeyInputLease, ShellInputTarget, VirtualKeyInput, VirtualKeyOrigin,
    MAX_VIRTUAL_KEY_SOURCES,
};

#[cfg(test)]
const SHIFT: u32 = 42;
#[cfg(test)]
const ALTGR: u32 = 100;
#[cfg(test)]
const CAPS: u32 = 58;
// Pointer events aggregate hardware devices; this is a controller namespace,
// never a fabricated hardware identity. Unplug retires only its Local sources.
const AGGREGATE_POINTER_DEVICE: u64 = u64::MAX;
const MAX_CONTACTS: usize = 16;
// Leave twelve action slots for policy, service and other shell responses.
const MAX_OWNED_SOURCES: usize = MAX_VIRTUAL_KEY_SOURCES - 12;
const MAX_DELIVERY_SOURCES: usize = MAX_OWNED_SOURCES;
const MAX_REPEATS: usize = 4;
const MAX_PENDING_DELIVERIES: usize = 32;

/// Physical key positions, not a reconstruction of their labels or text.
/// The accepted broker keymap supplies every legend, including symbols.
pub(super) const KEYBOARD_ROWS: &[&[u32]] = &[
    &[1, 41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14],
    &[15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27],
    &[58, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 43, 28],
    &[42, 86, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53],
    &[
        29, 56, 125, 100, 57, 110, 111, 102, 107, 105, 108, 103, 106, 104, 109,
    ],
];

thread_local! {
    static KEYBOARD_SURFACE_SEQUENCE: Cell<u32> = const { Cell::new(0) };
    static KEYBOARD_SOURCE_SEQUENCE: Cell<u32> = const { Cell::new(0) };
}
fn next_keyboard_surface() -> u64 {
    KEYBOARD_SURFACE_SEQUENCE.with(|sequence| {
        let Some(next) = sequence.get().checked_add(1) else {
            return 0;
        };
        sequence.set(next);
        (u64::from(std::process::id()) << 32) | u64::from(next)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct KeyboardContact {
    pub(super) device: u64,
    pub(super) contact: i32,
    pub(super) stream: u64,
    pub(super) tool: Option<u64>,
    pub(super) remote: Option<u64>,
}

/// Optional local-field fence. It conveys identity only, never surrounding text.
/// None honestly means window-level focus until a field provider is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyboardField {
    pub(super) identity: u64,
    pub(super) revision: u64,
}

impl From<seeddesk_ui::composition::Target> for KeyboardField {
    fn from(target: seeddesk_ui::composition::Target) -> Self {
        Self {
            identity: target.identity,
            revision: target.revision,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KeyboardLayer {
    #[default]
    Letters,
    Symbols,
}

/// Paint and hit testing may only select an action; all policy stays here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardAction {
    Show,
    Hide,
    Toggle,
    Layer(KeyboardLayer),
    Key(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeySelector {
    Shift,
    AltGr,
    Control,
    Alt,
    Super,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KeyboardKeyRole {
    #[default]
    Ordinary,
    Selector(KeySelector),
    Caps,
    UnsupportedSelector,
}
fn accepted_role(name: &str) -> KeyboardKeyRole {
    use KeySelector::*;
    match name {
        "Shift_L" | "Shift_R" => KeyboardKeyRole::Selector(Shift),
        "ISO_Level3_Shift" => KeyboardKeyRole::Selector(AltGr),
        "ISO_Level5_Shift" | "Mode_switch" => KeyboardKeyRole::UnsupportedSelector,
        "Control_L" | "Control_R" => KeyboardKeyRole::Selector(Control),
        "Alt_L" | "Alt_R" => KeyboardKeyRole::Selector(Alt),
        "Super_L" | "Super_R" | "Meta_L" | "Meta_R" => KeyboardKeyRole::Selector(Super),
        "Caps_Lock" => KeyboardKeyRole::Caps,
        _ => KeyboardKeyRole::Ordinary,
    }
}
/// Prepared from broker descriptions. No consumer computes XKB translations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KeyboardLabels {
    pub(super) role: KeyboardKeyRole,
    pub(super) base: String,
    pub(super) shift: String,
    pub(super) level_three: Option<String>,
    pub(super) shift_level_three: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyboardKeyView {
    pub(super) role: KeyboardKeyRole,
    pub(super) code: u32,
    pub(super) id: String,
    pub(super) label: String,
    pub(super) enabled: bool,
    pub(super) pressed: bool,
    pub(super) selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KeyboardView {
    pub(super) visible: bool,
    pub(super) surface_epoch: u64,
    pub(super) panel_id: String,
    pub(super) title: String,
    pub(super) show_label: String,
    pub(super) hide_label: String,
    pub(super) letters_label: String,
    pub(super) symbols_label: String,
    pub(super) layout_label: String,
    pub(super) ready: bool,
    pub(super) labels_current: bool,
    pub(super) level_five_unavailable: bool,
    pub(super) notice: Option<String>,
    pub(super) shift: bool,
    pub(super) altgr: bool,
    pub(super) caps: bool,
    pub(super) control: bool,
    pub(super) alt: bool,
    pub(super) super_key: bool,
    pub(super) layer: KeyboardLayer,
    pub(super) rows: Vec<Vec<KeyboardKeyView>>,
}

#[derive(Clone, Debug)]
struct HeldContact {
    source: u64,
    code: u32,
    role: KeyboardKeyRole,
    owned_selectors: Vec<KeySelector>,
    owned_codes: Vec<u32>,
    target: KeyInputLease,
    origin: VirtualKeyOrigin,
    field: Option<KeyboardField>,
    region: ShellInputTarget,
    modifier_used: bool,
    latch_before: bool,
    repeat: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct KeyboardSelectors {
    shift: bool,
    altgr: bool,
    level_five: bool,
    caps: bool,
    num: bool,
    modifiers: ShortcutModifiers,
}

fn origin_id(origin: VirtualKeyOrigin) -> Option<u64> {
    match origin {
        VirtualKeyOrigin::Local => None,
        VirtualKeyOrigin::Remote { input } => Some(input),
    }
}

struct KeyDelivery {
    device: u64,
    target: KeyInputLease,
    field: Option<KeyboardField>,
    origin: VirtualKeyOrigin,
    pending: VecDeque<(u32, ShortcutKeyState)>,
}
#[derive(Default)]
pub(super) struct KeyboardModel {
    visible: bool,
    surface_epoch: u64,
    target: Option<KeyInputLease>,
    field: Option<KeyboardField>,
    keyboard_epoch: u64,
    group: Option<u32>,
    current_group: u32,
    legend_locks: Option<(bool, bool)>,
    labels: BTreeMap<u32, KeyboardLabels>,
    contacts: BTreeMap<KeyboardContact, HeldContact>,
    source_origins: BTreeMap<u64, VirtualKeyOrigin>,
    deliveries: BTreeMap<u64, KeyDelivery>,
    canceled_sources: BTreeSet<u64>,
    latches: BTreeMap<(Option<u64>, u32), u64>,
    latch_devices: BTreeMap<u64, u64>,
    accepted_modifiers: ShortcutModifiers,
    accepted_shift: bool,
    accepted_altgr: bool,
    accepted_level_five: bool,
    caps: bool,
    num: bool,
    layer: KeyboardLayer,
    protected: bool,
    repeat_delay: u64,
    repeat_interval: u64,
}

impl KeyboardModel {
    fn owned_sources(&self) -> BTreeSet<u64> {
        self.source_origins
            .keys()
            .chain(self.deliveries.keys())
            .copied()
            .collect()
    }
    fn admits(&self, role: KeyboardKeyRole) -> bool {
        let reserve = usize::from(matches!(role, KeyboardKeyRole::Selector(_)));
        self.owned_sources().len() < MAX_OWNED_SOURCES - reserve
    }

    fn source(&mut self) -> Option<u64> {
        KEYBOARD_SOURCE_SEQUENCE.with(|sequence| {
            let next = sequence.get().checked_add(1)?;
            sequence.set(next);
            Some((u64::from(std::process::id()) << 32) | u64::from(next))
        })
    }

    /// Every lifetime boundary releases only sources this keyboard created.
    pub(super) fn cancel(&mut self) -> Vec<InputRoutingAction> {
        let mut sources: BTreeSet<_> = self.contacts.values().map(|hold| hold.source).collect();
        sources.extend(std::mem::take(&mut self.latches).into_values());
        sources.extend(self.deliveries.keys().copied());
        self.canceled_sources.extend(sources.iter().copied());
        self.contacts.clear();
        self.latch_devices.clear();
        self.source_origins.clear();
        self.deliveries.clear();
        sources
            .into_iter()
            .map(|source| InputRoutingAction::ReleaseVirtualKeys { source })
            .collect()
    }

    pub(super) fn synchronize(
        &mut self,
        target: Option<KeyInputLease>,
        field: Option<KeyboardField>,
    ) -> Vec<InputRoutingAction> {
        let target = target.filter(|lease| lease.validate().is_ok());
        if self.target == target && self.field == field {
            return Vec::new();
        }
        let released = self.cancel();
        if self.target.map(|lease| lease.keyboard_epoch) != target.map(|lease| lease.keyboard_epoch)
        {
            self.labels.clear();
            self.keyboard_epoch = 0;
        }
        self.target = target;
        self.field = field;
        released
    }

    /// Only a synchronous edit made by an accepted callback may carry this
    /// keyboard's pending typeahead forward. External engine proofs and later
    /// source observations never enter this path.
    fn follow_local_edit(&mut self, before: KeyboardField, after: KeyboardField) {
        if self.field != Some(before) || before.identity != after.identity {
            return;
        }
        self.field = Some(after);
        for hold in self
            .contacts
            .values_mut()
            .filter(|hold| hold.field == Some(before))
        {
            hold.field = Some(after);
        }
        for delivery in self
            .deliveries
            .values_mut()
            .filter(|delivery| delivery.field == Some(before))
        {
            delivery.field = Some(after);
        }
    }

    pub(super) fn visibility(&mut self, visible: bool) -> Vec<InputRoutingAction> {
        if self.visible == visible {
            return Vec::new();
        }
        let released = self.cancel();
        self.visible = visible;
        self.layer = KeyboardLayer::Letters;
        self.surface_epoch = next_keyboard_surface();
        released
    }

    pub(super) fn layer(&mut self, layer: KeyboardLayer) -> Vec<InputRoutingAction> {
        if layer == self.layer {
            return Vec::new();
        }
        let released = self.cancel();
        self.layer = layer;
        released
    }

    /// Reject stale labels; they can never enable keys against another keymap.
    pub(super) fn descriptions(
        &mut self,
        epoch: u64,
        group: u32,
        labels: BTreeMap<u32, KeyboardLabels>,
        selectors: KeyboardSelectors,
    ) -> Vec<InputRoutingAction> {
        if self
            .target
            .is_none_or(|target| target.keyboard_epoch != epoch)
            || epoch == 0
            || group != self.current_group
            || selectors.caps != self.caps
            || selectors.num != self.num
        {
            return Vec::new();
        }
        let released = if self.group.is_some_and(|old| old != group) {
            self.cancel()
        } else {
            Vec::new()
        };
        self.group = Some(group);
        self.labels = labels;
        self.keyboard_epoch = epoch;
        self.legend_locks = Some((selectors.caps, selectors.num));
        released
    }

    /// Request-state facts are current; event-time legend selectors are not.
    fn current_selectors(
        &mut self,
        group: u32,
        selectors: KeyboardSelectors,
    ) -> Vec<InputRoutingAction> {
        let released = if self.current_group != group {
            let released = self.cancel();
            self.labels.clear();
            self.keyboard_epoch = 0;
            self.group = None;
            self.legend_locks = None;
            released
        } else {
            Vec::new()
        };
        self.current_group = group;
        self.accepted_shift = selectors.shift;
        self.accepted_altgr = selectors.altgr;
        self.accepted_level_five = selectors.level_five;
        self.accepted_modifiers = selectors.modifiers;
        self.caps = selectors.caps;
        self.num = selectors.num;
        released
    }

    pub(super) fn repeat_policy(&mut self, repeat: Option<KeyRepeatSchedule>) {
        self.repeat_delay = repeat.map_or(0, |repeat| repeat.delay_micros);
        self.repeat_interval = repeat.map_or(0, |repeat| repeat.interval_micros);
        if repeat.is_none() {
            self.contacts
                .values_mut()
                .for_each(|hold| hold.repeat = None);
        }
    }

    fn selector(&self, selector: KeySelector) -> bool {
        let physical = match selector {
            KeySelector::Shift => self.accepted_shift,
            KeySelector::AltGr => self.accepted_altgr,
            KeySelector::Control => self.accepted_modifiers.ctrl,
            KeySelector::Alt => self.accepted_modifiers.alt,
            KeySelector::Super => self.accepted_modifiers.logo,
        };
        physical
            || self.latches.keys().any(|(_, code)| {
                self.labels
                    .get(code)
                    .is_some_and(|labels| labels.role == KeyboardKeyRole::Selector(selector))
            })
            || self.contacts.values().any(|hold| {
                hold.role == KeyboardKeyRole::Selector(selector)
                    || hold.owned_selectors.contains(&selector)
            })
    }
    fn selector_code(&self, selector: KeySelector) -> Option<u32> {
        self.labels.iter().find_map(|(code, labels)| {
            (labels.role == KeyboardKeyRole::Selector(selector)).then_some(*code)
        })
    }
    fn shift(&self) -> bool {
        self.selector(KeySelector::Shift)
    }
    fn altgr(&self) -> bool {
        self.selector(KeySelector::AltGr)
    }
    fn prepared_label(&self, code: u32) -> Option<(&str, bool, bool)> {
        let labels = self.labels.get(&code)?;
        if labels.role == KeyboardKeyRole::UnsupportedSelector || !self.labels_current() {
            return None;
        }
        let shift = self.shift();
        let altgr = self.altgr();
        if self.layer == KeyboardLayer::Letters || is_control(code, labels.role) {
            let label = match (shift, altgr) {
                (false, false) => Some(&labels.base),
                (true, false) => Some(&labels.shift),
                (false, true) => labels.level_three.as_ref(),
                (true, true) => labels.shift_level_three.as_ref(),
            }
            .or_else(|| is_control(code, labels.role).then_some(&labels.base))?;
            return (!label.is_empty()).then_some((label.as_str(), shift, altgr));
        }
        let candidates = [
            (Some(&labels.base), false, false),
            (Some(&labels.shift), true, false),
            (labels.level_three.as_ref(), false, true),
            (labels.shift_level_three.as_ref(), true, true),
        ];
        candidates
            .into_iter()
            .find_map(|(label, needs_shift, needs_altgr)| {
                if (shift && !needs_shift)
                    || (altgr && !needs_altgr)
                    || (needs_shift && self.selector_code(KeySelector::Shift).is_none())
                    || (needs_altgr && self.selector_code(KeySelector::AltGr).is_none())
                {
                    return None;
                }
                let label = label?;
                (!label.is_empty()
                    && label.chars().any(|character| {
                        !character.is_alphanumeric() && !character.is_whitespace()
                    }))
                .then_some((label.as_str(), needs_shift, needs_altgr))
            })
    }
    fn ready(&self) -> bool {
        self.visible
            && self.surface_epoch != 0
            && self
                .target
                .is_some_and(|target| target.keyboard_epoch == self.keyboard_epoch)
            && self.group == Some(self.current_group)
    }
    fn labels_current(&self) -> bool {
        self.ready()
            && self.legend_locks == Some((self.caps, self.num))
            && !self.accepted_level_five
    }
    fn delivery_selectors(&self, code: u32) -> Option<(bool, bool)> {
        let labels = self.labels.get(&code)?;
        if labels.role == KeyboardKeyRole::UnsupportedSelector || self.accepted_level_five {
            return None;
        }
        if self.layer == KeyboardLayer::Letters && !self.labels_current() {
            // A known physical code still goes through accepted XKB. Captions
            // wait for current locks; they never choose a stale Symbols chord.
            return (!labels.base.is_empty()).then_some((self.shift(), self.altgr()));
        }
        self.prepared_label(code)
            .map(|(_, shift, altgr)| (shift, altgr))
    }

    /// A Down captures both the broker destination and the current local field.
    pub(super) fn press(
        &mut self,
        contact: KeyboardContact,
        region: ShellInputTarget,
        code: u32,
    ) -> Vec<InputRoutingAction> {
        self.press_from(contact, region, code, VirtualKeyOrigin::Local)
    }
    pub(super) fn press_from(
        &mut self,
        contact: KeyboardContact,
        region: ShellInputTarget,
        code: u32,
        origin: VirtualKeyOrigin,
    ) -> Vec<InputRoutingAction> {
        if contact.remote
            != match origin {
                VirtualKeyOrigin::Local => None,
                VirtualKeyOrigin::Remote { input } => Some(input),
            }
            || matches!(origin, VirtualKeyOrigin::Remote { input: 0 })
            || !self.ready()
            || contact.device == 0
            || contact.contact < 0
            || contact.stream == 0
            || region
                != (ShellInputTarget::Region {
                    id: 0x4f534b,
                    epoch: self.surface_epoch,
                })
            || self.contacts.contains_key(&contact)
            || self.contacts.len() >= MAX_CONTACTS
            || !self.admits(
                self.labels
                    .get(&code)
                    .map_or(KeyboardKeyRole::Ordinary, |labels| labels.role),
            )
            || self.deliveries.len() >= MAX_DELIVERY_SOURCES
            || !KEYBOARD_ROWS.iter().any(|row| row.contains(&code))
            || !self.labels.contains_key(&code)
        {
            return Vec::new();
        }
        let Some(source) = self.source() else {
            return Vec::new();
        };
        let target = self.target.expect("ready target");
        if matches!(origin, VirtualKeyOrigin::Remote { .. }) && self.protected {
            return Vec::new();
        }
        let role = self.labels.get(&code).expect("described key").role;
        let is_modifier = matches!(role, KeyboardKeyRole::Selector(_));
        let Some((needs_shift, needs_altgr)) = self.delivery_selectors(code) else {
            return Vec::new();
        };
        self.mint_delivery(source, contact.device, target, origin);
        self.source_origins.insert(source, origin);
        let latch_before = self.latches.keys().any(|(owner, latched)| {
            *owner == origin_id(origin)
                && self
                    .labels
                    .get(latched)
                    .is_some_and(|labels| labels.role == role)
        });
        let mut actions = Vec::new();
        let mut owned_selectors = Vec::new();
        let mut owned_codes = Vec::new();
        for hold in self.contacts.values_mut() {
            hold.repeat = None;
        }
        if !is_modifier && role != KeyboardKeyRole::Caps {
            for hold in self
                .contacts
                .values_mut()
                .filter(|hold| matches!(hold.role, KeyboardKeyRole::Selector(_)))
            {
                hold.modifier_used = true;
            }
            // Transfer only same-origin one-shot intent. Live selector sources
            // already affect broker translation and retain their own release.
            // Symbol-bank selectors express an explicit bank choice.
            for selector in [
                KeySelector::Shift,
                KeySelector::AltGr,
                KeySelector::Control,
                KeySelector::Alt,
                KeySelector::Super,
            ] {
                let latched = self.latches.keys().any(|(owner, code)| {
                    *owner == origin_id(origin)
                        && self.labels.get(code).is_some_and(|labels| {
                            labels.role == KeyboardKeyRole::Selector(selector)
                        })
                });
                let bank = self.layer == KeyboardLayer::Symbols
                    && !is_control(code, role)
                    && ((selector == KeySelector::Shift && needs_shift)
                        || (selector == KeySelector::AltGr && needs_altgr));
                if latched || bank {
                    let code = self
                        .latches
                        .keys()
                        .find_map(|(owner, code)| {
                            (*owner == origin_id(origin)
                                && self.labels.get(code).is_some_and(|labels| {
                                    labels.role == KeyboardKeyRole::Selector(selector)
                                }))
                            .then_some(*code)
                        })
                        .or_else(|| self.selector_code(selector));
                    if let Some(code) = code {
                        owned_selectors.push(selector);
                        owned_codes.push(code);
                        actions.push(key(source, target, origin, code, ShortcutKeyState::Pressed));
                    }
                }
            }
        }
        actions.push(key(source, target, origin, code, ShortcutKeyState::Pressed));
        self.contacts.insert(
            contact,
            HeldContact {
                source,
                target,
                origin,
                field: self.field,
                region,
                code,
                role,
                owned_selectors,
                owned_codes,
                modifier_used: false,
                latch_before,
                repeat: (target.target
                    == seeddesk_core::desktop_protocol::KeyInputTarget::Generation
                    && !is_modifier
                    && role != KeyboardKeyRole::Caps
                    && !self.selector(KeySelector::Control)
                    && (!self.selector(KeySelector::Alt) || self.altgr())
                    && !self.selector(KeySelector::Super)
                    && !matches!(code, 1 | 15 | 28)
                    && self.repeat_interval != 0)
                    .then_some(self.repeat_delay),
            },
        );
        if !is_modifier && role != KeyboardKeyRole::Caps {
            let consumed: Vec<_> = self
                .latches
                .keys()
                .filter(|(owner, _)| *owner == origin_id(origin))
                .copied()
                .collect();
            for latch in consumed {
                let source = self.latches.remove(&latch).expect("owned latch");
                self.source_origins.remove(&source);
                self.latch_devices.remove(&source);
                self.canceled_sources.insert(source);
                actions.push(InputRoutingAction::ReleaseVirtualKeys { source });
            }
        }
        self.remember(&actions);
        actions
    }

    pub(super) fn release(
        &mut self,
        contact: KeyboardContact,
        region: ShellInputTarget,
        cancelled: bool,
    ) -> Vec<InputRoutingAction> {
        let Some(hold) = self.contacts.get(&contact) else {
            return Vec::new();
        };
        if hold.region != region {
            return Vec::new();
        }
        let hold = self.contacts.remove(&contact).expect("captured contact");
        self.source_origins.remove(&hold.source);
        if cancelled {
            self.deliveries.remove(&hold.source);
            self.canceled_sources.insert(hold.source);
        }
        let mut actions = Vec::new();
        if !cancelled {
            actions.push(key(
                hold.source,
                hold.target,
                hold.origin,
                hold.code,
                ShortcutKeyState::Released,
            ));
            for code in &hold.owned_codes {
                actions.push(key(
                    hold.source,
                    hold.target,
                    hold.origin,
                    *code,
                    ShortcutKeyState::Released,
                ));
            }
        }
        actions.push(InputRoutingAction::ReleaseVirtualKeys {
            source: hold.source,
        });
        if !cancelled
            && !hold.modifier_used
            && matches!(hold.role, KeyboardKeyRole::Selector(_))
            && hold.target.is_current(self.target)
            && hold.field == self.field
        {
            let latch = (origin_id(hold.origin), hold.code);
            let old: Vec<_> = self
                .latches
                .keys()
                .filter(|(owner, code)| {
                    *owner == origin_id(hold.origin)
                        && self
                            .labels
                            .get(code)
                            .is_some_and(|labels| labels.role == hold.role)
                })
                .copied()
                .collect();
            for latch in old {
                let source = self.latches.remove(&latch).expect("owned selector latch");
                self.source_origins.remove(&source);
                self.latch_devices.remove(&source);
                self.canceled_sources.insert(source);
                actions.push(InputRoutingAction::ReleaseVirtualKeys { source });
            }
            if !hold.latch_before && self.owned_sources().len() < MAX_OWNED_SOURCES {
                if let Some(source) = self.source() {
                    self.mint_delivery(source, contact.device, hold.target, hold.origin);
                    self.source_origins.insert(source, hold.origin);
                    actions.push(key(
                        source,
                        hold.target,
                        hold.origin,
                        hold.code,
                        ShortcutKeyState::Pressed,
                    ));
                    self.latches.insert(latch, source);
                    self.latch_devices.insert(source, contact.device);
                }
            }
        }
        self.remember(&actions);
        actions
    }

    pub(super) fn remove_device(&mut self, device: u64) -> Vec<InputRoutingAction> {
        self.retire_device(device, false)
    }

    fn retire_device(&mut self, device: u64, local_only: bool) -> Vec<InputRoutingAction> {
        let sources: BTreeSet<_> = self
            .deliveries
            .iter()
            .filter_map(|(source, delivery)| {
                (delivery.device == device
                    && (!local_only || delivery.origin == VirtualKeyOrigin::Local))
                    .then_some(*source)
            })
            .collect();
        self.contacts
            .retain(|_, hold| !sources.contains(&hold.source));
        self.latches.retain(|_, source| !sources.contains(source));
        for source in &sources {
            self.latch_devices.remove(source);
            self.source_origins.remove(source);
            self.deliveries.remove(source);
            self.canceled_sources.insert(*source);
        }
        sources
            .into_iter()
            .map(|source| InputRoutingAction::ReleaseVirtualKeys { source })
            .collect()
    }

    pub(super) fn end_origin(&mut self, input: u64) -> Vec<InputRoutingAction> {
        let mut sources: BTreeSet<_> = self
            .source_origins
            .iter()
            .filter_map(|(source, origin)| {
                (*origin == VirtualKeyOrigin::Remote { input }).then_some(*source)
            })
            .collect();
        sources.extend(self.deliveries.iter().filter_map(|(source, delivery)| {
            (delivery.origin == VirtualKeyOrigin::Remote { input }).then_some(*source)
        }));
        self.canceled_sources.extend(sources.iter().copied());
        self.contacts
            .retain(|_, hold| !sources.contains(&hold.source));
        self.latches.retain(|_, source| !sources.contains(source));
        self.deliveries
            .retain(|_, delivery| delivery.origin != VirtualKeyOrigin::Remote { input });
        for source in &sources {
            self.source_origins.remove(source);
            self.latch_devices.remove(source);
        }
        sources
            .into_iter()
            .map(|source| InputRoutingAction::ReleaseVirtualKeys { source })
            .collect()
    }

    /// Elapsed time is supplied by the session/manual clock, never wall time.
    pub(super) fn advance(&mut self, elapsed_micros: u64) -> Vec<InputRoutingAction> {
        let mut actions = Vec::new();
        if !self.ready() {
            return actions;
        }
        for hold in self.contacts.values_mut() {
            let Some(until) = hold.repeat else {
                continue;
            };
            if !hold.target.is_current(self.target) || hold.field != self.field {
                continue;
            }
            let mut debt = elapsed_micros;
            let mut next = until;
            let mut pending = self
                .deliveries
                .get(&hold.source)
                .map_or(0, |delivery| delivery.pending.len());
            for _ in 0..MAX_REPEATS {
                if debt < next {
                    break;
                }
                // Keep room for every final explicit Up even while callbacks lag.
                if pending + 2 + hold.owned_codes.len() + 1 > MAX_PENDING_DELIVERIES {
                    debt = 0;
                    next = self.repeat_interval;
                    break;
                }
                debt -= next;
                actions.push(key(
                    hold.source,
                    hold.target,
                    hold.origin,
                    hold.code,
                    ShortcutKeyState::Released,
                ));
                actions.push(key(
                    hold.source,
                    hold.target,
                    hold.origin,
                    hold.code,
                    ShortcutKeyState::Pressed,
                ));
                pending += 2;
                next = self.repeat_interval;
            }
            hold.repeat = Some(next.checked_sub(debt).unwrap_or(self.repeat_interval));
        }
        self.remember(&actions);
        actions
    }

    fn mint_delivery(
        &mut self,
        source: u64,
        device: u64,
        target: KeyInputLease,
        origin: VirtualKeyOrigin,
    ) {
        self.deliveries.insert(
            source,
            KeyDelivery {
                device,
                target,
                field: self.field,
                origin,
                pending: VecDeque::new(),
            },
        );
    }

    fn remember(&mut self, actions: &[InputRoutingAction]) {
        for action in actions {
            if let InputRoutingAction::VirtualKey { input } = action {
                let delivery = self
                    .deliveries
                    .get_mut(&input.source)
                    .expect("a key delivery retains its minting device until source end");
                debug_assert!(delivery.pending.len() < MAX_PENDING_DELIVERIES);
                delivery.pending.push_back((input.code, input.state));
            }
        }
    }
    fn accept_delivery(
        &mut self,
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
        key: KeyPress,
    ) -> bool {
        let Some(delivery) = self.deliveries.get_mut(&source) else {
            return false;
        };
        if !target.is_current(self.target)
            || delivery.target != target
            || delivery.origin != origin
            || key.remote != matches!(origin, VirtualKeyOrigin::Remote { .. })
            || key.broker_owned
            || delivery.field != self.field
            || (self.protected && matches!(delivery.origin, VirtualKeyOrigin::Remote { .. }))
            || delivery.pending.front() != Some(&(key.evdev_code, key.state))
        {
            return false;
        }
        delivery.pending.pop_front();
        true
    }
    fn source_ended(
        &mut self,
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
    ) -> bool {
        let known = self
            .deliveries
            .get(&source)
            .is_some_and(|delivery| delivery.origin == origin && delivery.target == target)
            || self.contacts.values().any(|hold| {
                hold.source == source && hold.origin == origin && hold.target == target
            });
        if !known {
            return false;
        }
        self.deliveries.remove(&source);
        self.source_origins.remove(&source);
        self.latch_devices.remove(&source);
        self.latches.retain(|_, held| *held != source);
        self.contacts.retain(|_, held| held.source != source);
        true
    }

    pub(super) fn next_wake(&self) -> Option<u64> {
        self.contacts.values().filter_map(|hold| hold.repeat).min()
    }

    pub(super) fn view(&self) -> KeyboardView {
        let shift = self.shift();
        let altgr = self.altgr();
        let ready = self.ready();
        KeyboardView {
            visible: self.visible,
            surface_epoch: self.surface_epoch,
            panel_id: format!("onscreen-keyboard.panel.{}", self.surface_epoch),
            title: String::new(),
            show_label: String::new(),
            hide_label: String::new(),
            letters_label: String::new(),
            symbols_label: String::new(),
            layout_label: String::new(),
            ready,
            labels_current: self.labels_current(),
            level_five_unavailable: self.accepted_level_five,
            notice: None,
            shift,
            altgr,
            caps: self.caps,
            control: self.selector(KeySelector::Control),
            alt: self.selector(KeySelector::Alt),
            super_key: self.selector(KeySelector::Super),
            layer: self.layer,
            rows: KEYBOARD_ROWS
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|code| {
                            let labels = self.labels.get(code);
                            let prepared = self.prepared_label(*code);
                            let label = prepared.map_or_else(
                                || {
                                    labels
                                        .filter(|labels| {
                                            labels.role == KeyboardKeyRole::UnsupportedSelector
                                        })
                                        .map_or_else(
                                            || {
                                                if labels.is_some() && ready {
                                                    "…".into()
                                                } else {
                                                    String::new()
                                                }
                                            },
                                            |labels| labels.base.clone(),
                                        )
                                },
                                |(label, _, _)| label.to_owned(),
                            );
                            KeyboardKeyView {
                                role: labels
                                    .map_or(KeyboardKeyRole::Ordinary, |labels| labels.role),
                                code: *code,
                                id: format!("onscreen-keyboard.key.{code}"),
                                label,
                                enabled: ready
                                    && self.delivery_selectors(*code).is_some()
                                    && self.admits(
                                        labels.map_or(KeyboardKeyRole::Ordinary, |labels| {
                                            labels.role
                                        }),
                                    ),
                                pressed: self.contacts.values().any(|hold| hold.code == *code),
                                selected: match labels.map(|labels| labels.role) {
                                    Some(KeyboardKeyRole::Selector(selector)) => {
                                        self.selector(selector)
                                    }
                                    Some(KeyboardKeyRole::Caps) => self.caps,
                                    _ => false,
                                },
                            }
                        })
                        .collect()
                })
                .collect(),
        }
    }
}

fn is_control(code: u32, role: KeyboardKeyRole) -> bool {
    role != KeyboardKeyRole::Ordinary || matches!(code, 1 | 14 | 15 | 28 | 57 | 102..=111)
}

fn key(
    source: u64,
    target: KeyInputLease,
    origin: VirtualKeyOrigin,
    code: u32,
    state: ShortcutKeyState,
) -> InputRoutingAction {
    InputRoutingAction::VirtualKey {
        input: VirtualKeyInput {
            source,
            target,
            origin,
            code,
            state,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::desktop_protocol::KeyInputTarget;
    pub(super) fn ready() -> KeyboardModel {
        let mut model = KeyboardModel::default();
        model.synchronize(
            Some(KeyInputLease {
                target: KeyInputTarget::Generation,
                epoch: 1,
                keyboard_epoch: 1,
            }),
            None,
        );
        model.visibility(true);
        model.descriptions(
            1,
            0,
            KEYBOARD_ROWS
                .iter()
                .flat_map(|row| row.iter())
                .map(|code| {
                    (
                        *code,
                        KeyboardLabels {
                            role: match *code {
                                SHIFT => KeyboardKeyRole::Selector(KeySelector::Shift),
                                ALTGR => KeyboardKeyRole::Selector(KeySelector::AltGr),
                                29 => KeyboardKeyRole::Selector(KeySelector::Control),
                                56 => KeyboardKeyRole::Selector(KeySelector::Alt),
                                125 => KeyboardKeyRole::Selector(KeySelector::Super),
                                CAPS => KeyboardKeyRole::Caps,
                                _ => KeyboardKeyRole::Ordinary,
                            },
                            base: format!("{code}"),
                            shift: format!("shift-{code}"),
                            level_three: Some(format!("altgr-{code}")),
                            shift_level_three: Some(format!("both-{code}")),
                        },
                    )
                })
                .collect(),
            KeyboardSelectors::default(),
        );
        model.repeat_policy(Some(KeyRepeatSchedule {
            delay_micros: 500_000,
            interval_micros: 50_000,
        }));
        model
    }
    fn contact(id: i32) -> KeyboardContact {
        KeyboardContact {
            device: 1,
            contact: id,
            stream: 1,
            tool: None,
            remote: None,
        }
    }
    fn region(model: &KeyboardModel) -> ShellInputTarget {
        ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: model.surface_epoch,
        }
    }
    #[test]
    fn contacts_release_only_their_own_sources_and_cancel_never_latches() {
        let mut model = ready();
        let r = region(&model);
        let a = model.press(contact(1), r, SHIFT);
        let b = model.press(contact(2), r, 30);
        assert_eq!(b.len(), 1);
        let release = model.release(contact(1), r, true);
        let InputRoutingAction::VirtualKey { input } = a[0] else {
            panic!()
        };
        assert_eq!(
            release,
            vec![InputRoutingAction::ReleaseVirtualKeys {
                source: input.source
            }]
        );
        assert!(!model.latches.contains_key(&(None, SHIFT)));
        assert_eq!(model.contacts.len(), 1);
        assert!(model.cancel().iter().any(|action| *action
            == InputRoutingAction::ReleaseVirtualKeys {
                source: match b[0] {
                    InputRoutingAction::VirtualKey { input } => input.source,
                    _ => panic!(),
                }
            }));
    }
    #[test]
    fn tapped_selectors_prepare_labels_and_are_consumed_by_one_character() {
        let mut model = ready();
        let r = region(&model);
        model.press(contact(1), r, ALTGR);
        model.release(contact(1), r, false);
        assert!(model.view().altgr);
        assert_eq!(model.view().rows[2][1].label, "altgr-30");
        let typed = model.press(contact(2), r, 30);
        assert_eq!(typed.len(), 3);
        assert!(!model.latches.contains_key(&(None, ALTGR)));
        assert_eq!(model.release(contact(2), r, false).len(), 3);
    }
    #[test]
    fn focus_field_layout_hide_and_old_regions_fence_held_keys() {
        let mut model = ready();
        let r = region(&model);
        model.press(contact(1), r, 30);
        assert_eq!(
            model
                .synchronize(
                    model.target,
                    Some(KeyboardField {
                        identity: 1,
                        revision: 2
                    })
                )
                .len(),
            1
        );
        assert!(model.advance(1_000_000).is_empty());
        model.press(contact(1), r, SHIFT);
        assert_eq!(model.visibility(false).len(), 1);
        model.visibility(true);
        assert!(model.press(contact(1), r, 30).is_empty());
        let mut target = model.target.unwrap();
        target.keyboard_epoch += 1;
        model.synchronize(Some(target), None);
        model.descriptions(1, 0, BTreeMap::new(), KeyboardSelectors::default());
        assert!(!model.view().ready);
    }
    #[test]
    fn caps_caption_lag_keeps_letters_delivery_and_blocks_stale_symbols() {
        let mut model = ready();
        let region = region(&model);
        let before = model.labels.clone();
        let caps = model.press(contact(1), region, CAPS);
        assert!(matches!(caps[0], InputRoutingAction::VirtualKey { input } if input.code == CAPS));
        model.release(contact(1), region, false);
        model.current_selectors(
            0,
            KeyboardSelectors {
                caps: true,
                ..KeyboardSelectors::default()
            },
        );
        let view = model.view();
        assert!(view.caps && !view.labels_current);
        let letter = view
            .rows
            .into_iter()
            .flatten()
            .find(|key| key.code == 30)
            .unwrap();
        assert_eq!(letter.label, "…");
        assert!(letter.enabled);
        model.descriptions(1, 0, before.clone(), KeyboardSelectors::default());
        assert!(model.view().caps && !model.view().labels_current);
        let press = model.press(contact(2), region, 30);
        assert!(matches!(press[0], InputRoutingAction::VirtualKey { input } if input.code == 30));
        let InputRoutingAction::VirtualKey { input } = press[0] else {
            panic!()
        };
        model.release(contact(2), region, false);
        assert!(model.accept_delivery(
            input.source,
            input.origin,
            input.target,
            KeyPress {
                press_serial: 0,
                physical_modifiers: None,
                remote: false,
                other_modifiers: false,
                keysym: 0x41,
                evdev_code: 30,
                state: ShortcutKeyState::Pressed,
                text: Some('A'),
                modifiers: ShortcutModifiers::default(),
                broker_owned: false,
            }
        ));
        model.layer(KeyboardLayer::Symbols);
        assert!(model.press(contact(3), region, 30).is_empty());
        model.descriptions(
            1,
            0,
            before,
            KeyboardSelectors {
                caps: true,
                ..KeyboardSelectors::default()
            },
        );
        assert!(model.view().labels_current);
        model.current_selectors(
            0,
            KeyboardSelectors {
                caps: true,
                level_five: true,
                ..KeyboardSelectors::default()
            },
        );
        model.layer(KeyboardLayer::Letters);
        assert!(model.view().level_five_unavailable);
        assert!(model.press(contact(3), region, 30).is_empty());
    }

    #[test]
    fn unsupported_selectors_never_impersonate_altgr_or_supply_symbol_bank_chords() {
        use seeddesk_core::desktop_protocol::KeyLegend;
        use seeddesk_locale::Language;
        for name in ["ISO_Level5_Shift", "Mode_switch"] {
            let mut model = ready();
            let region = region(&model);
            let legend = KeyLegend {
                keysym: 1,
                symbol_name: name.into(),
                text: String::new(),
            };
            assert_eq!(accepted_role(name), KeyboardKeyRole::UnsupportedSelector);
            for language in [Language::English, Language::German] {
                let label = key_label(&legend, language);
                assert!(!label.contains("AltGr"));
                let selector = model.labels.get_mut(&ALTGR).unwrap();
                selector.role = accepted_role(name);
                selector.base = label.clone();
                let view = model
                    .view()
                    .rows
                    .into_iter()
                    .flatten()
                    .find(|key| key.code == ALTGR)
                    .unwrap();
                assert_eq!(view.label, label);
                assert!(!view.enabled);
                assert!(model.press(contact(1), region, ALTGR).is_empty());
                assert!(model.latches.is_empty());
            }
            let letter = model.labels.get_mut(&30).unwrap();
            letter.base = "a".into();
            letter.shift = "A".into();
            letter.level_three = Some("@".into());
            letter.shift_level_three = None;
            model.layer(KeyboardLayer::Symbols);
            assert!(model.press(contact(2), region, 30).is_empty());
            assert_eq!(model.selector_code(KeySelector::AltGr), None);
            model.labels.get_mut(&ALTGR).unwrap().role = accepted_role("ISO_Level3_Shift");
            assert_eq!(model.selector_code(KeySelector::AltGr), Some(ALTGR));
            assert_eq!(model.press(contact(2), region, 30).len(), 2);
        }
    }

    #[test]
    fn symbol_layer_prepares_accepted_labels_and_owns_one_selector_per_contact() {
        let mut model = ready();
        let r = region(&model);
        model.labels.get_mut(&30).unwrap().base = "a".into();
        model.labels.get_mut(&30).unwrap().shift = "A".into();
        model.labels.get_mut(&30).unwrap().level_three = Some("@".into());
        model.layer(KeyboardLayer::Symbols);
        assert_eq!(model.view().rows[2][1].label, "@");
        let input = model.press(contact(1), r, 30);
        assert_eq!(input.len(), 2);
        let InputRoutingAction::VirtualKey { input: selector } = input[0] else {
            panic!()
        };
        let InputRoutingAction::VirtualKey { input: character } = input[1] else {
            panic!()
        };
        assert_eq!(selector.code, ALTGR);
        assert_eq!(selector.source, character.source);
        model.release(contact(1), r, false);
        assert_eq!(model.view().layer, KeyboardLayer::Symbols);
        let unavailable = model.labels.get_mut(&31).unwrap();
        unavailable.base = "s".into();
        unavailable.shift = "S".into();
        unavailable.level_three = None;
        unavailable.shift_level_three = None;
        assert!(!model.view().rows[2][2].enabled);
        assert!(model.press(contact(2), r, 31).is_empty());
    }
    #[test]
    fn shortcut_modifiers_are_owned_once_and_follow_accepted_remapped_roles() {
        let mut model = ready();
        let r = region(&model);
        for (code, selector) in [
            (29, KeySelector::Control),
            (56, KeySelector::Alt),
            (125, KeySelector::Super),
        ] {
            model.press(contact(1), r, code);
            model.release(contact(1), r, false);
            assert!(model.selector(selector));
            let chord = model.press(contact(2), r, 30);
            assert_eq!(chord.len(), 3);
            assert!(model.advance(1_000_000).is_empty());
            let InputRoutingAction::VirtualKey { input: modifier } = chord[0] else {
                panic!()
            };
            assert_eq!(modifier.code, code);
            assert_eq!(model.latches.len(), 0);
            model.release(contact(2), r, false);
        }
        model.labels.get_mut(&29).unwrap().role = KeyboardKeyRole::Caps;
        model.labels.get_mut(&58).unwrap().role = KeyboardKeyRole::Selector(KeySelector::Control);
        model.press(contact(1), r, 58);
        model.release(contact(1), r, false);
        let chord = model.press(contact(2), r, 30);
        let InputRoutingAction::VirtualKey { input: modifier } = chord[0] else {
            panic!()
        };
        assert_eq!(modifier.code, 58);
        assert!(model.view().control); // chord source owns the transferred selector.
        model.release(contact(2), r, false);
        assert!(!model.view().control);
        model.cancel();
    }
    #[test]
    fn live_modifiers_are_never_copied_and_latches_keep_their_origin() {
        let mut model = ready();
        let r = region(&model);
        model.accepted_shift = true;
        let typed = model.press(contact(1), r, 30);
        assert_eq!(typed.len(), 1); // broker physical Shift owns the selector.
        model.accepted_shift = false;
        assert!(!model.view().shift);
        model.release(contact(1), r, false);

        let mut remote = contact(2);
        remote.remote = Some(7);
        let origin = VirtualKeyOrigin::Remote { input: 7 };
        model.press_from(remote, r, SHIFT, origin);
        let typed = model.press(contact(1), r, 30);
        assert_eq!(typed.len(), 1);
        let InputRoutingAction::VirtualKey { input: local } = typed[0] else {
            panic!()
        };
        let revoked = model.end_origin(7);
        assert_eq!(revoked.len(), 1);
        assert!(!revoked.contains(&InputRoutingAction::ReleaseVirtualKeys {
            source: local.source
        }));
        assert!(!model.view().shift);
        model.release(contact(1), r, false);

        model.press_from(remote, r, SHIFT, origin);
        model.release(remote, r, false);
        assert!(model.latches.contains_key(&(Some(7), SHIFT)));
        let typed = model.press(contact(1), r, 30);
        assert_eq!(typed.len(), 1); // local contact cannot transfer a remote latch.
        assert!(model.latches.contains_key(&(Some(7), SHIFT)));
        model.end_origin(7);
        assert!(!model.view().shift);
        model.release(contact(1), r, false);

        model.press(contact(1), r, ALTGR);
        model.release(contact(1), r, false);
        assert!(!model.remove_device(1).is_empty());
        assert!(model.deliveries.is_empty());
        assert!(!model.view().altgr);
    }

    #[test]
    fn sent_press_survives_normal_up_once_but_cancel_hide_or_origin_end_retires_it() {
        let mut model = ready();
        let r = region(&model);
        let press = model.press(contact(1), r, 30);
        let InputRoutingAction::VirtualKey { input } = press[0] else {
            panic!()
        };
        model.release(contact(1), r, false);
        let key = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: false,
            other_modifiers: false,
            keysym: 0x61,
            evdev_code: 30,
            text: Some('a'),
            state: ShortcutKeyState::Pressed,
            modifiers: Default::default(),
            broker_owned: false,
        };
        assert!(model.accept_delivery(input.source, input.origin, input.target, key));
        assert!(!model.accept_delivery(input.source, input.origin, input.target, key));
        let press = model.press(contact(1), r, 30);
        let InputRoutingAction::VirtualKey { input } = press[0] else {
            panic!()
        };
        model.release(contact(1), r, true);
        assert!(!model.accept_delivery(input.source, input.origin, input.target, key));
        let mut remote = contact(2);
        remote.remote = Some(7);
        let press = model.press_from(remote, r, 30, VirtualKeyOrigin::Remote { input: 7 });
        let InputRoutingAction::VirtualKey { input } = press[0] else {
            panic!()
        };
        model.release(remote, r, false);
        model.end_origin(7);
        assert!(!model.accept_delivery(input.source, input.origin, input.target, key));
    }
    #[test]
    fn source_ended_retires_closed_taps_and_admission_bounds_all_cancellation_actions() {
        let mut model = ready();
        let r = region(&model);
        for input in 0..6 {
            for code in [SHIFT, ALTGR, 29, 56, 125] {
                let origin = if input == 0 {
                    VirtualKeyOrigin::Local
                } else {
                    VirtualKeyOrigin::Remote { input }
                };
                let mut id = contact(1);
                id.remote = origin_id(origin);
                let pressed = model.press_from(id, r, code, origin);
                let released = model.release(id, r, false);
                for action in pressed.into_iter().chain(released) {
                    match action {
                        InputRoutingAction::VirtualKey { input } => {
                            assert!(model.accept_delivery(
                                input.source,
                                input.origin,
                                input.target,
                                KeyPress {
                                    press_serial: 0,
                                    physical_modifiers: None,
                                    remote: matches!(input.origin, VirtualKeyOrigin::Remote { .. }),
                                    other_modifiers: false,
                                    keysym: 0,
                                    evdev_code: input.code,
                                    state: input.state,
                                    text: None,
                                    modifiers: ShortcutModifiers::default(),
                                    broker_owned: false,
                                }
                            ));
                        }
                        InputRoutingAction::ReleaseVirtualKeys { source } => {
                            model.source_ended(source, origin, model.target.unwrap());
                        }
                        _ => panic!("key lifecycle actions only"),
                    }
                }
                assert!(model.owned_sources().len() <= MAX_OWNED_SOURCES);
            }
        }
        let cancel = model.cancel();
        assert!(cancel.len() <= MAX_OWNED_SOURCES);
        assert!(cancel.iter().all(|action| action.validate().is_ok()));
        assert!(model.owned_sources().is_empty());
    }

    #[test]
    fn physical_joins_and_leaves_virtual_holds_without_sticking_or_clearing_them() {
        reset_onscreen_keyboard();
        let down = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: false,
            other_modifiers: false,
            keysym: 0x61,
            evdev_code: 30,
            state: ShortcutKeyState::Pressed,
            text: Some('a'),
            modifiers: ShortcutModifiers::default(),
            broker_owned: false,
        };
        let up = KeyPress {
            state: ShortcutKeyState::Released,
            ..down
        };
        let mut held =
            with_virtual_source(9, || source_shortcut_transition(&BTreeSet::new(), down).0);
        held = source_shortcut_transition(&held, down).0;
        held = shortcut_source_ended(&held, 9).unwrap();
        assert_eq!(held, BTreeSet::from([30]));
        held = source_shortcut_transition(&held, up).0;
        assert!(held.is_empty());

        held = source_shortcut_transition(&held, down).0;
        held = with_virtual_source(10, || source_shortcut_transition(&held, down).0);
        held = source_shortcut_transition(&held, up).0;
        assert_eq!(held, BTreeSet::from([30]));
        held = shortcut_source_ended(&held, 10).unwrap();
        assert!(held.is_empty());
        reset_onscreen_keyboard();
    }

    #[test]
    fn lagging_repeat_reserves_final_releases_and_origin_end_retires_closed_taps() {
        let mut model = ready();
        let region = region(&model);
        let origin = VirtualKeyOrigin::Remote { input: 8 };
        let contact = KeyboardContact {
            remote: Some(8),
            ..contact(1)
        };
        model.press_from(contact, region, 30, origin);
        for _ in 0..20 {
            model.advance(1_000_000);
        }
        assert!(model
            .deliveries
            .values()
            .all(|delivery| delivery.pending.len() < MAX_PENDING_DELIVERIES));
        model.release(contact, region, false);
        assert!(model.contacts.is_empty());
        assert!(model
            .deliveries
            .values()
            .all(|delivery| delivery.pending.len() <= MAX_PENDING_DELIVERIES));
        let sources = model.deliveries.keys().copied().collect::<BTreeSet<_>>();
        let ended = model.end_origin(8);
        assert_eq!(ended.len(), sources.len());
        assert_eq!(model.canceled_sources, sources);
        assert!(model.deliveries.is_empty());
        assert!(model.next_wake().is_none());
    }

    #[test]
    fn keyboard_reset_never_reuses_source_or_panel_lifetimes() {
        let mut first = ready();
        let first_surface = first.surface_epoch;
        let first_source = first.source().unwrap();
        reset_onscreen_keyboard();
        let mut second = ready();
        assert_ne!(second.surface_epoch, first_surface);
        assert_ne!(second.source().unwrap(), first_source);
    }

    #[test]
    fn source_shortcut_union_preserves_independent_physical_and_virtual_holds() {
        reset_onscreen_keyboard();
        let key = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: false,
            other_modifiers: false,
            keysym: 0x61,
            evdev_code: 30,
            state: ShortcutKeyState::Pressed,
            text: Some('a'),
            modifiers: ShortcutModifiers::default(),
            broker_owned: false,
        };
        let (mut held, _) = source_shortcut_transition(&BTreeSet::new(), key);
        held = with_virtual_source(1, || source_shortcut_transition(&held, key).0);
        held = with_virtual_source(2, || source_shortcut_transition(&held, key).0);
        let up = KeyPress {
            state: ShortcutKeyState::Released,
            ..key
        };
        held = with_virtual_source(1, || source_shortcut_transition(&held, up).0);
        assert!(held.contains(&30));
        held = shortcut_source_ended(&held, 2).unwrap();
        assert!(held.contains(&30));
        held = source_shortcut_transition(&held, up).0;
        assert!(held.is_empty());
        reset_onscreen_keyboard();
    }

    #[test]
    fn native_window_keys_stay_held_without_generation_repeat() {
        let mut model = ready();
        let mut target = model.target.unwrap();
        target.target = KeyInputTarget::Window {
            window: 7,
            client_connection: 9,
        };
        model.synchronize(Some(target), None);
        let r = region(&model);
        model.press(contact(1), r, 30);
        assert!(model.advance(1_000_000).is_empty());
        assert_eq!(model.next_wake(), None);
        assert_eq!(model.contacts.len(), 1);
    }
    #[test]
    fn repeat_obeys_manual_time_and_drops_excess_debt() {
        let mut model = ready();
        let r = region(&model);
        model.press(contact(1), r, 14);
        assert!(model.advance(499_999).is_empty());
        assert_eq!(model.advance(1).len(), 2);
        assert_eq!(model.next_wake(), Some(50_000));
        assert_eq!(model.advance(u64::MAX).len(), MAX_REPEATS * 2);
        assert_eq!(model.next_wake(), Some(50_000));
        model.remove_device(1);
        assert!(model.advance(500_000).is_empty());
    }
}

/// A trusted local compose state. It stores neither an editor's surrounding
/// text nor a serialized secret; successive OSK contacts share this state.
pub(super) struct LocalCompose {
    state: xkbcommon::xkb::compose::State,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ComposeResult {
    Ignored,
    Pending,
    Commit(String),
    Cancelled,
}
impl LocalCompose {
    pub(super) fn new() -> Option<Self> {
        let context = xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_FLAGS);
        // The standard Compose table is layout-independent. XKB still owns
        // the keysym fed here; no letter or layout mapping is rebuilt locally.
        let table = xkbcommon::xkb::compose::Table::new_from_locale(
            &context,
            OsStr::new("C.UTF-8"),
            xkbcommon::xkb::compose::COMPILE_NO_FLAGS,
        )
        .ok()?;
        Some(Self {
            state: xkbcommon::xkb::compose::State::new(
                &table,
                xkbcommon::xkb::compose::STATE_NO_FLAGS,
            ),
        })
    }
    pub(super) fn reset(&mut self) {
        self.state.reset();
    }
    pub(super) fn feed(&mut self, keysym: u32) -> ComposeResult {
        if keysym == 0 {
            return if self.state.status() == xkbcommon::xkb::compose::Status::Composing {
                ComposeResult::Pending
            } else {
                ComposeResult::Ignored
            };
        }
        self.feed_bounded(keysym, MAX_SESSION_SECRET_BYTES)
    }
    fn feed_bounded(&mut self, keysym: u32, max_bytes: usize) -> ComposeResult {
        use xkbcommon::xkb::{
            compose::{FeedResult, Status},
            Keysym,
        };
        if self.state.feed(Keysym::new(keysym)) == FeedResult::Ignored {
            return ComposeResult::Ignored;
        }
        match self.state.status() {
            Status::Nothing => ComposeResult::Ignored,
            Status::Composing => ComposeResult::Pending,
            Status::Cancelled => {
                self.reset();
                ComposeResult::Cancelled
            }
            Status::Composed => {
                // Query exact length via FFI: xkbcommon crate's utf8() truncates at 256 bytes.
                let raw = self.state.get_raw_ptr();
                // SAFETY: raw remains owned by this state; a null buffer with
                // length zero only asks xkbcommon for its required byte count.
                let size = unsafe {
                    xkbcommon::xkb::ffi::compose::xkb_compose_state_get_utf8(
                        raw,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                let result = if size <= 0 || size as usize > max_bytes {
                    ComposeResult::Cancelled
                } else {
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(size as usize + 1).is_err() {
                        self.reset();
                        return ComposeResult::Cancelled;
                    }
                    bytes.resize(size as usize + 1, 0u8);
                    // SAFETY: the size was queried from this unchanged state,
                    // and the buffer includes the trailing NUL byte.
                    let read = unsafe {
                        xkbcommon::xkb::ffi::compose::xkb_compose_state_get_utf8(
                            raw,
                            bytes.as_mut_ptr().cast(),
                            bytes.len(),
                        )
                    };
                    if read != size {
                        ComposeResult::Cancelled
                    } else {
                        bytes.truncate(size as usize);
                        match String::from_utf8(bytes) {
                            Ok(text) if !text.chars().any(char::is_control) => {
                                ComposeResult::Commit(text)
                            }
                            _ => ComposeResult::Cancelled,
                        }
                    }
                };
                self.reset();
                result
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposeScope {
    lease: Option<seeddesk_core::desktop_protocol::KeyInputLease>,
    owner: String,
    reset: u64,
    editor: u64,
    group: u32,
}
thread_local! {
    static LOCAL_EDITOR_REVISION: Cell<u64> = const { Cell::new(1) };
    static SECURE_COMPOSE: RefCell<Option<(ComposeScope, LocalCompose)>> = const { RefCell::new(None) };
    static SHELL_COMPOSE: RefCell<Option<(ShellComposeScope, LocalCompose)>> = const { RefCell::new(None) };
}
pub(super) fn reset_local_compose() {
    SECURE_COMPOSE.with(|held| *held.borrow_mut() = None);
    SHELL_COMPOSE.with(|held| *held.borrow_mut() = None);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShellComposeScope {
    lease: Option<KeyInputLease>,
    field: seeddesk_ui::composition::Target,
    group: u32,
    origin: VirtualKeyOrigin,
}

/// Called at the existing local-field policy join, after modal barriers. Manual
/// keys use accepted XKB facts and local Compose, never an external engine grab.
pub(super) fn manual_shell_text_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    if key.broker_owned || key.state != ShortcutKeyState::Pressed {
        return None;
    }
    let source = virtual_key_source()?;
    let origin = KEYBOARD.with(|runtime| {
        runtime
            .borrow()
            .model
            .deliveries
            .get(&source)
            .map(|delivery| delivery.origin)
    })?;
    let mut target = shell_text_input_target(state)?;
    if key.modifiers.ctrl
        || key.modifiers.logo
        || (key.modifiers.alt && !key.other_modifiers)
        || desktop_text_field_command(key).is_some()
        || matches!(
            key.evdev_code,
            RETURN_EVDEV_CODE
                | KEYPAD_ENTER_EVDEV_CODE
                | ESCAPE_EVDEV_CODE
                | TAB_EVDEV_CODE
                | UP_EVDEV_CODE
                | DOWN_EVDEV_CODE
                | PAGE_UP_EVDEV_CODE
                | PAGE_DOWN_EVDEV_CODE
                | HOME_EVDEV_CODE
                | END_EVDEV_CODE
        )
    {
        SHELL_COMPOSE.with(|held| *held.borrow_mut() = None);
        return None;
    }
    let scope = ShellComposeScope {
        lease: state.input_routing.keyboard_target,
        field: target,
        group: state.keyboard.group,
        origin,
    };
    let starts = SHELL_COMPOSE.with(|held| {
        held.borrow()
            .as_ref()
            .is_none_or(|(previous, _)| *previous != scope)
    });
    let result = SHELL_COMPOSE.with(|held| {
        let mut held = held.borrow_mut();
        if starts {
            *held = LocalCompose::new().map(|compose| (scope, compose));
        }
        held.as_mut()
            .map_or(ComposeResult::Ignored, |(_, compose)| {
                compose.feed(key.keysym)
            })
    });
    if result == ComposeResult::Ignored && key.text.is_none_or(char::is_control) {
        return None;
    }
    let context = if starts {
        // Starting manual input invalidates queued external preedit/commits as
        // well as reinjection proofs. Its own Compose continuation follows the
        // resulting local revision, independently of the engine.
        cancel_shell_composition();
        let action = settle_shell_text_input(state);
        target = shell_text_input_target(state)?;
        SHELL_COMPOSE.with(|held| {
            if let Some((scope, _)) = held.borrow_mut().as_mut() {
                scope.field = target;
            }
        });
        action
    } else {
        DesktopAction::None
    };
    let action = match result {
        ComposeResult::Pending | ComposeResult::Cancelled => DesktopAction::None,
        ComposeResult::Commit(text) => {
            insert_shell_text(state, target, &text).unwrap_or(DesktopAction::None)
        }
        ComposeResult::Ignored => {
            let text = key.text.filter(|character| !character.is_control())?;
            insert_shell_text(state, target, text.encode_utf8(&mut [0; 4]))
                .unwrap_or(DesktopAction::None)
        }
    };
    Some((desktop_actions([context, action]), true))
}

fn local_editor_revision() -> u64 {
    LOCAL_EDITOR_REVISION.with(Cell::get)
}
pub(super) fn retire_local_secret_editor() {
    LOCAL_EDITOR_REVISION.with(|revision| {
        revision.set(
            revision
                .get()
                .checked_add(1)
                .expect("local editor lifetime exhausted"),
        )
    });
    reset_local_compose();
}

pub(super) fn compose_lock_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    if key.broker_owned || key.state != ShortcutKeyState::Pressed {
        return None;
    }
    let observation = lock_authentication_observation(state);
    if !observation.input_ready
        || key.modifiers.ctrl
        || (key.modifiers.alt && !state.keyboard.other_modifiers)
        || key.modifiers.logo
    {
        reset_local_compose();
        return None;
    }
    if matches!(
        key.evdev_code,
        BACKSPACE_EVDEV_CODE
            | DELETE_EVDEV_CODE
            | RETURN_EVDEV_CODE
            | KEYPAD_ENTER_EVDEV_CODE
            | ESCAPE_EVDEV_CODE
            | TAB_EVDEV_CODE
            | LEFT_EVDEV_CODE
            | RIGHT_EVDEV_CODE
            | UP_EVDEV_CODE
            | DOWN_EVDEV_CODE
            | HOME_EVDEV_CODE
            | END_EVDEV_CODE
    ) {
        reset_local_compose();
        return None;
    }
    let keysym = key.keysym;
    let scope = ComposeScope {
        lease: state.input_routing.keyboard_target,
        owner: observation.scope,
        reset: observation.reset_sequence,
        editor: local_editor_revision(),
        group: state.keyboard.group,
    };
    let result = SECURE_COMPOSE.with(|held| {
        let mut held = held.borrow_mut();
        if held.as_ref().is_none_or(|(previous, _)| *previous != scope) {
            *held = LocalCompose::new().map(|compose| (scope, compose));
        }
        held.as_mut()
            .map_or(ComposeResult::Ignored, |(_, compose)| {
                if keysym == 0 {
                    // NoSymbol is a direct passthrough only outside composition.
                    // A pending sequence never also inserts raw KeyPress.text.
                    if compose.state.status() == xkbcommon::xkb::compose::Status::Composing {
                        ComposeResult::Pending
                    } else {
                        ComposeResult::Ignored
                    }
                } else {
                    compose.feed(keysym)
                }
            })
    });
    match result {
        ComposeResult::Ignored => None,
        ComposeResult::Pending | ComposeResult::Cancelled => Some((DesktopAction::None, true)),
        ComposeResult::Commit(mut text) => {
            let action = insert_lock_text(state, &text);
            wipe(&mut text);
            Some((action, true))
        }
    }
}

#[cfg(test)]
mod compose_tests {
    use super::*;
    pub(super) fn compose(table: &[u8]) -> LocalCompose {
        let context = xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_FLAGS);
        let table = xkbcommon::xkb::compose::Table::new_from_buffer(
            &context,
            table,
            "C.UTF-8",
            xkbcommon::xkb::compose::FORMAT_TEXT_V1,
            xkbcommon::xkb::compose::COMPILE_NO_FLAGS,
        )
        .unwrap();
        LocalCompose {
            state: xkbcommon::xkb::compose::State::new(
                &table,
                xkbcommon::xkb::compose::STATE_NO_FLAGS,
            ),
        }
    }
    #[test]
    fn bounded_compose_commit_is_complete_or_rejected_atomically_and_resets() {
        // Keep the entry within the parser's own string limit, and vary the
        // editor's bound to exercise rejection of a valid composed result.
        let text = "é".repeat(64);
        let table = format!("<dead_acute> <e> : \"{text}\"\n");
        let mut compose = compose(table.as_bytes());
        assert_eq!(compose.feed_bounded(0xfe51, 64), ComposeResult::Pending);
        assert_eq!(compose.feed_bounded(0x65, 64), ComposeResult::Cancelled);
        assert_eq!(compose.feed(0x65), ComposeResult::Ignored);
        assert_eq!(compose.feed(0xfe51), ComposeResult::Pending);
        assert_eq!(compose.feed(0x65), ComposeResult::Commit(text));
    }
    #[test]
    fn local_secret_commit_is_atomic_and_secret_text_never_migrates() {
        let mut state = super::super::tests::desk_state();
        clear_lock_conversation();
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        insert_lock_text(&mut state, "e\u{301}ab");
        assert_eq!(lock_secret_length(), 4);
        let encoded = serde_json::to_string(&state.generation_state).unwrap();
        assert!(!encoded.contains("e\u{301}ab"));
        select_lock_secret();
        insert_lock_text(&mut state, &"x".repeat(MAX_SESSION_SECRET_BYTES + 1));
        assert_eq!(lock_secret_length(), 4);
        insert_lock_text(&mut state, &"é".repeat(MAX_SESSION_SECRET_BYTES / 2));
        assert_eq!(lock_secret_length(), MAX_SESSION_SECRET_BYTES / 2);
        insert_lock_text(&mut state, "x");
        assert_eq!(lock_secret_length(), MAX_SESSION_SECRET_BYTES / 2);
        clear_lock_conversation();
    }
    #[test]
    fn compose_preserves_full_utf8_and_resets_cancelled_or_expired_sequence() {
        let mut compose =
            compose(b"<dead_acute> <e> : \"e\\314\\201\"\n<Multi_key> <a> <b> : \"ab\"\n");
        assert_eq!(compose.feed(0xfe51), ComposeResult::Pending);
        assert_eq!(compose.feed(0x65), ComposeResult::Commit("e\u{301}".into()));
        assert_eq!(compose.feed(0xff20), ComposeResult::Pending);
        assert_eq!(compose.feed(0x61), ComposeResult::Pending);
        assert_eq!(compose.feed(0x62), ComposeResult::Commit("ab".into()));
        assert_eq!(compose.feed(0xfe51), ComposeResult::Pending);
        compose.reset();
        assert_eq!(compose.feed(0x65), ComposeResult::Ignored);
        assert_eq!(compose.feed(0xfe51), ComposeResult::Pending);
        assert_eq!(compose.feed(0xff1b), ComposeResult::Cancelled);
    }
}

/// GUI supplies this one shared geometry to paint/inspection/hit dispatch.
/// This is a presentation entrypoint, not a second keyboard state machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KeyboardGeometry {
    pub(super) panel: Option<Rect>,
    pub(super) controls: Vec<(KeyboardAction, Rect)>,
    pub(super) access: Vec<Rect>,
}
impl KeyboardGeometry {
    fn at(&self, point: Point, visible: bool) -> Option<KeyboardAction> {
        if self.access.iter().any(|rect| rect.contains(point)) {
            return Some(KeyboardAction::Toggle);
        }
        if !visible {
            return None;
        }
        self.controls
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .map(|(action, _)| *action)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PenKeyboardTrigger {
    Tip,
    Button(u32),
}
impl PenKeyboardTrigger {
    fn primary(self) -> bool {
        self == Self::Tip || self == Self::Button(PRIMARY_POINTER_BUTTON)
    }
}
fn pen_trigger(
    change: seeddesk_core::desktop_protocol::DesktopTabletChange,
) -> Option<(PenKeyboardTrigger, bool)> {
    use seeddesk_core::desktop_protocol::DesktopTabletChange;
    match change {
        DesktopTabletChange::Tip { down } => Some((PenKeyboardTrigger::Tip, down)),
        DesktopTabletChange::Button { button, state } => Some((
            PenKeyboardTrigger::Button(button),
            state == DesktopPointerButtonState::Pressed,
        )),
        _ => None,
    }
}

#[derive(Default)]
struct KeyboardRuntime {
    model: KeyboardModel,
    geometry: KeyboardGeometry,
    description_request: Option<u64>,
    raw_descriptions: Option<seeddesk_core::desktop_protocol::KeyDescriptionsEvent>,
    label_language: Option<seeddesk_locale::Language>,
    description_sequence: u32,
    policy: seeddesk_core::desktop_protocol::ShellInputPolicy,
    retiring: Vec<InputRoutingAction>,
    clicks: BTreeMap<KeyboardContact, (ShellInputTarget, KeyboardAction)>,
    pointer: BTreeMap<Option<u64>, (Option<KeyboardAction>, u64)>,
    lock_scope: Option<(String, u64, u64)>,
    pen_positions: BTreeMap<(u64, u64), (InputTime, Point)>,
    pen_triggers: BTreeMap<KeyboardContact, BTreeMap<PenKeyboardTrigger, u64>>,
    touch_started: BTreeMap<KeyboardContact, (u64, ShellInputTarget)>,
    pen_started: BTreeMap<KeyboardContact, (u64, ShellInputTarget)>,
}
thread_local! { static KEYBOARD: RefCell<KeyboardRuntime> = RefCell::new(KeyboardRuntime::default()); }

/// Ownership namespace only; live remote grant admission belongs to the broker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ShortcutInputSource {
    #[default]
    Physical,
    Virtual(u64),
    Remote(u64),
}
#[derive(Default)]
struct ShortcutKeySources {
    physical: BTreeSet<u32>,
    synthetic: BTreeMap<ShortcutInputSource, BTreeSet<u32>>,
}
impl ShortcutKeySources {
    fn union(&self) -> BTreeSet<u32> {
        self.physical
            .iter()
            .chain(self.synthetic.values().flat_map(|keys| keys.iter()))
            .copied()
            .collect()
    }
}
thread_local! {
    static KEY_SOURCE_CONTEXT: Cell<ShortcutInputSource> = const { Cell::new(ShortcutInputSource::Physical) };
    static SHORTCUT_KEY_SOURCES: RefCell<ShortcutKeySources> = RefCell::new(ShortcutKeySources::default());
    static SWITCHER_SOURCE: Cell<Option<ShortcutInputSource>> = const { Cell::new(None) };
    static SUPER_TAP_SOURCES: RefCell<BTreeSet<ShortcutInputSource>> = const { RefCell::new(BTreeSet::new()) };
}
pub(super) fn virtual_key_source() -> Option<u64> {
    match KEY_SOURCE_CONTEXT.with(Cell::get) {
        ShortcutInputSource::Virtual(source) => Some(source),
        _ => None,
    }
}
pub(super) fn current_key_source() -> ShortcutInputSource {
    KEY_SOURCE_CONTEXT.with(Cell::get)
}
pub(super) fn switcher_source_is_current() -> bool {
    SWITCHER_SOURCE
        .with(Cell::get)
        .is_none_or(|source| source == current_key_source())
}
/// Present only this source's tap to the existing policy, retaining independent
/// taps and recording who started the one visible switcher.
pub(super) fn with_source_gestures<T>(
    state: &mut DesktopState,
    work: impl FnOnce(&mut DesktopState) -> T,
) -> T {
    let source = current_key_source();
    let armed = SUPER_TAP_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        if !generation_state(state).super_tap {
            sources.clear();
        }
        if sources.is_empty() && generation_state(state).super_tap {
            sources.insert(ShortcutInputSource::Physical);
        }
        sources.contains(&source)
    });
    update_generation_state(state, |g| g.super_tap = armed);
    let had_switcher = switcher_state(state).is_some();
    let result = work(state);
    let armed = generation_state(state).super_tap;
    let any = SUPER_TAP_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        if armed {
            sources.insert(source);
        } else {
            sources.remove(&source);
        }
        !sources.is_empty()
    });
    update_generation_state(state, |g| g.super_tap = any);
    if switcher_state(state).is_none() {
        SWITCHER_SOURCE.with(|owner| owner.set(None));
    } else if !had_switcher {
        SWITCHER_SOURCE.with(|owner| owner.set(Some(source)));
    }
    result
}
pub(super) fn restore_current_modifiers(state: &mut DesktopState) {
    HELD_MODIFIERS.with(|modifiers| modifiers.set(state.input_routing.modifiers));
    revalidate_current_application_shortcuts(state);
}
/// An accepted key snapshot belongs to this policy call only. Later pointer,
/// repeat and presentation work reads the broker's current request facts.
pub(super) fn with_key_snapshot<T>(
    state: &mut DesktopState,
    key: KeyPress,
    work: impl FnOnce(&mut DesktopState) -> T,
) -> T {
    let other_modifiers = state.keyboard.other_modifiers;
    state.set_keyboard_other_modifiers(key.other_modifiers);
    track_held_modifiers(key);
    let result = work(state);
    // The stroke-local interpretation must not rewrite broker observations:
    // the current aggregate routing snapshot may already include a latch change.
    state.set_keyboard_other_modifiers(other_modifiers);
    restore_current_modifiers(state);
    result
}
pub(super) fn with_virtual_source<T>(source: u64, work: impl FnOnce() -> T) -> T {
    with_key_source(ShortcutInputSource::Virtual(source), work)
}
pub(super) fn with_key_source<T>(source: ShortcutInputSource, work: impl FnOnce() -> T) -> T {
    let previous = KEY_SOURCE_CONTEXT.with(|context| context.replace(source));
    let result = work();
    KEY_SOURCE_CONTEXT.with(|context| context.set(previous));
    result
}
/// Existing shortcut policy sees an effective union, while ownership stays
/// process-local and source-specific. A virtual Up cannot remove a physical
/// or another origin's hold of the same key.
pub(super) fn source_shortcut_transition(
    current: &BTreeSet<u32>,
    key: KeyPress,
) -> (BTreeSet<u32>, bool) {
    SHORTCUT_KEY_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        if sources.union() != *current {
            sources.physical = current.clone();
            sources.synthetic.clear();
        }
        let already = current.contains(&key.evdev_code);
        let source = current_key_source();
        let keys = match source {
            ShortcutInputSource::Physical => &mut sources.physical,
            source => sources.synthetic.entry(source).or_default(),
        };
        match key.state {
            ShortcutKeyState::Pressed => {
                keys.insert(key.evdev_code);
            }
            ShortcutKeyState::Released => {
                keys.remove(&key.evdev_code);
            }
        }
        if source != ShortcutInputSource::Physical && keys.is_empty() {
            sources.synthetic.remove(&source);
        }
        (
            sources.union(),
            key.state == ShortcutKeyState::Pressed && already,
        )
    })
}
#[cfg(test)]
pub(super) fn shortcut_source_ended(current: &BTreeSet<u32>, source: u64) -> Option<BTreeSet<u32>> {
    shortcut_input_source_ended(current, ShortcutInputSource::Virtual(source))
}
pub(super) fn shortcut_input_source_ended(
    current: &BTreeSet<u32>,
    source: ShortcutInputSource,
) -> Option<BTreeSet<u32>> {
    SHORTCUT_KEY_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        if sources.union() != *current {
            sources.physical = current.clone();
            sources.synthetic.clear();
            return None;
        }
        sources.synthetic.remove(&source)?;
        Some(sources.union())
    })
}
fn retire_virtual_controller_source(state: &mut DesktopState, source: u64) {
    retire_virtual_shortcut_source(state, source);
    retire_controller_gestures(state, ShortcutInputSource::Virtual(source));
}
fn retire_controller_gestures(state: &mut DesktopState, source: ShortcutInputSource) {
    let (owned, any) = SUPER_TAP_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        (sources.remove(&source), !sources.is_empty())
    });
    if owned {
        update_generation_state(state, |g| g.super_tap = any);
    }
    let owns_switcher = SWITCHER_SOURCE.with(|owner| {
        if owner.get() == Some(source) {
            owner.set(None);
            true
        } else {
            false
        }
    });
    if owns_switcher {
        close_switcher(state, SwitcherEnd::Cancel);
    }
}
fn retire_canceled_keyboard_sources(state: &mut DesktopState, runtime: &mut KeyboardRuntime) {
    for source in std::mem::take(&mut runtime.model.canceled_sources) {
        retire_virtual_controller_source(state, source);
    }
}
/// Only Physical requests enter physical aids/repeat. A Remote request carries
/// the broker's admitted grant; this adapter adds no second grant authority.
pub(super) fn handle_key_from_source(
    state: &mut DesktopState,
    key: KeyPress,
    source: KeyInputSource,
    repeat: Option<KeyRepeatSchedule>,
) -> (DesktopAction, bool) {
    let remote = matches!(
        source,
        KeyInputSource::Remote { .. }
            | KeyInputSource::Virtual {
                origin: VirtualKeyOrigin::Remote { .. },
                ..
            }
    );
    if source.validate().is_err() || key.remote != remote || (remote && key.broker_owned) {
        return (DesktopAction::None, true);
    }
    match source {
        KeyInputSource::Physical => handle_key(state, key, repeat),
        KeyInputSource::Remote { input } => {
            if InteractionRoute::of(state).local_only() {
                return (DesktopAction::None, true);
            }
            with_key_source(ShortcutInputSource::Remote(input), || {
                with_key_snapshot(state, key, |state| {
                    with_source_gestures(state, |state| handle_key_policy(state, key, None, false))
                })
            })
        }
        KeyInputSource::Virtual {
            source,
            origin,
            target,
        } => {
            let settled = settle_onscreen_keyboard(state);
            let valid = InteractionRoute::of(state).keyboard() == InteractionOwner::Shell
                && !(key.remote && InteractionRoute::of(state).local_only())
                && matches!(
                    target.target,
                    seeddesk_core::desktop_protocol::KeyInputTarget::Window { .. }
                )
                && KEYBOARD.with(|runtime| {
                    runtime
                        .borrow_mut()
                        .model
                        .accept_delivery(source, origin, target, key)
                });
            if !valid {
                return (settled, true);
            }
            let (action, consumed) = handle_virtual_controller_key(state, source, key, true);
            (desktop_actions([settled, action]), consumed)
        }
    }
}

fn handle_virtual_controller_key(
    state: &mut DesktopState,
    source: u64,
    key: KeyPress,
    client_destination: bool,
) -> (DesktopAction, bool) {
    with_key_snapshot(state, key, |state| {
        with_virtual_source(source, || {
            let role = KEYBOARD.with(|runtime| {
                runtime
                    .borrow()
                    .model
                    .labels
                    .get(&key.evdev_code)
                    .map_or(KeyboardKeyRole::Ordinary, |labels| labels.role)
            });
            // Selector latch housekeeping and explicit Ups update ownership without
            // becoming bare-Super activation or another shortcut Down.
            if key.state == ShortcutKeyState::Released || role != KeyboardKeyRole::Ordinary {
                track_application_shortcut_key(state, key);
                if key.state == ShortcutKeyState::Released
                    && !key.modifiers.alt
                    && SWITCHER_SOURCE.with(Cell::get) == Some(ShortcutInputSource::Virtual(source))
                {
                    SWITCHER_SOURCE.with(|owner| owner.set(None));
                    close_switcher(state, SwitcherEnd::Switch);
                }
                return (DesktopAction::None, false);
            }
            with_source_gestures(state, |state| {
                handle_key_policy(state, key, None, client_destination)
            })
        })
    })
}

/// Only a harmless visibility preference survives reload; all holds, targets,
/// labels, repeat and composition are fresh process-local state.
pub(super) fn keyboard_view(state: &DesktopState) -> KeyboardView {
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let language = persistent_state(state).locale.language;
        if runtime.label_language != Some(language) {
            if let Some(descriptions) = runtime
                .raw_descriptions
                .as_ref()
                .filter(|descriptions| descriptions_are_current(state, descriptions))
            {
                let labels = prepared_key_labels(descriptions, language);
                runtime.model.labels = labels;
                runtime.label_language = Some(language);
            }
        }
        let mut view = runtime.model.view();
        view.visible = generation_state(state).onscreen_keyboard_visible && permitted(state);
        let german = persistent_state(state).locale.language == seeddesk_locale::Language::German;
        view.title = if german {
            "Bildschirmtastatur"
        } else {
            "On-screen Keyboard"
        }
        .into();
        view.show_label = if german {
            "Tastatur anzeigen"
        } else {
            "Show keyboard"
        }
        .into();
        view.hide_label = if german {
            "Tastatur ausblenden"
        } else {
            "Hide keyboard"
        }
        .into();
        view.letters_label = if german { "Buchstaben" } else { "Letters" }.into();
        view.symbols_label = if german { "Symbole" } else { "Symbols" }.into();
        view.notice = if view.level_five_unavailable {
            Some(
                if german {
                    "Die aktive Tastaturebene wird nicht unterstützt."
                } else {
                    "This keyboard level is unavailable."
                }
                .into(),
            )
        } else if view.ready && !view.labels_current {
            Some(
                if german {
                    "Tastenbeschriftungen werden aktualisiert."
                } else {
                    "Updating key labels."
                }
                .into(),
            )
        } else {
            None
        };
        view.layout_label = state
            .keyboard
            .policy
            .as_ref()
            .map_or_else(String::new, |policy| {
                let index = usize::try_from(state.keyboard.group).unwrap_or(0);
                let layout = policy.layout.split(',').nth(index).unwrap_or_default();
                let variant = policy.variant.split(',').nth(index).unwrap_or_default();
                if variant.is_empty() {
                    layout.to_uppercase()
                } else {
                    format!("{} ({variant})", layout.to_uppercase())
                }
            });
        view
    })
}

pub(super) fn install_keyboard_geometry(geometry: KeyboardGeometry) {
    KEYBOARD.with(|runtime| runtime.borrow_mut().geometry = geometry);
}

fn routing(actions: impl IntoIterator<Item = InputRoutingAction>) -> DesktopAction {
    desktop_actions(
        actions
            .into_iter()
            .map(|input| DesktopAction::InputRouting { input }),
    )
}
fn permitted(state: &DesktopState) -> bool {
    matches!(
        InteractionRoute::of(state).keyboard(),
        InteractionOwner::Shell | InteractionOwner::Lock
    )
}

fn settle_keyboard_runtime(
    state: &mut DesktopState,
    runtime: &mut KeyboardRuntime,
) -> DesktopAction {
    restore_current_modifiers(state);
    let allowed = permitted(state);
    let target = if allowed {
        state.input_routing.keyboard_target
    } else {
        None
    };
    let protected = generation_state(state).locked();
    if runtime.model.protected != protected {
        runtime.model.protected = protected;
        let released = runtime.model.cancel();
        if runtime.model.visible {
            runtime.model.surface_epoch = next_keyboard_surface();
        }
        reset_local_compose();
        // The ordinary target fence below shares this cancellation action.
        runtime.retiring.extend(released);
    }
    let target_changed = runtime.model.target != target;
    if target_changed {
        reset_local_compose();
        runtime.clicks.clear();
        runtime.touch_started.clear();
        runtime.pen_started.clear();
        runtime.pen_triggers.clear();
    }
    let mut actions = std::mem::take(&mut runtime.retiring);
    let text_context = settle_shell_text_input(state);
    let field = if protected {
        Some(KeyboardField {
            identity: local_editor_revision(),
            revision: lock_authentication_observation(state).reset_sequence,
        })
    } else if matches!(
        target.map(|lease| lease.target),
        Some(seeddesk_core::desktop_protocol::KeyInputTarget::Generation)
    ) {
        shell_text_input_target(state).map(KeyboardField::from)
    } else {
        None
    };
    if runtime.model.field != field {
        reset_local_compose();
    }
    actions.extend(runtime.model.synchronize(target, field));
    if runtime.model.current_group != state.keyboard.group {
        reset_local_compose();
    }
    actions.extend(runtime.model.current_selectors(
        state.keyboard.group,
        KeyboardSelectors {
            shift: state.input_routing.modifiers.shift,
            altgr: state.input_routing.level_three,
            level_five: state.input_routing.level_five,
            caps: state.keyboard.caps_lock,
            num: state.keyboard.num_lock,
            modifiers: state.input_routing.modifiers,
        },
    ));
    let lock_scope = if generation_state(state).locked() {
        let observation = lock_authentication_observation(state);
        Some((
            observation.scope,
            observation.reset_sequence,
            local_editor_revision(),
        ))
    } else {
        None
    };
    if runtime.lock_scope != lock_scope {
        actions.extend(runtime.model.cancel());
        runtime.clicks.clear();
        runtime.touch_started.clear();
        runtime.pen_started.clear();
        runtime.pen_triggers.clear();
        reset_local_compose();
        runtime.lock_scope = lock_scope;
    }
    let visible = generation_state(state).onscreen_keyboard_visible && allowed;
    let visibility_changed = runtime.model.visible != visible;
    if visibility_changed {
        reset_local_compose();
        runtime.clicks.clear();
        runtime.touch_started.clear();
        runtime.pen_started.clear();
        runtime.pen_triggers.clear();
    }
    actions.extend(runtime.model.visibility(visible));
    runtime.model.repeat_policy(
        key_repeat_schedule(effective_key_repeat(state)).expect("validated repeat policy"),
    );
    let mut effects = vec![text_context, routing(actions)];
    if visible && target.is_some() && (runtime.description_request.is_none() || visibility_changed)
    {
        runtime.description_sequence = runtime
            .description_sequence
            .checked_add(1)
            .expect("keyboard description sequence exhausted");
        let request =
            (u64::from(std::process::id()) << 32) | u64::from(runtime.description_sequence);
        runtime.description_request = Some(request);
        effects.push(DesktopAction::InputRouting {
            input: InputRoutingAction::DescribeKeys {
                request,
                codes: KEYBOARD_ROWS
                    .iter()
                    .flat_map(|row| row.iter().copied())
                    .collect(),
            },
        });
    }
    if !visible {
        if let Some(request) = runtime.description_request.take() {
            effects.push(DesktopAction::InputRouting {
                input: InputRoutingAction::DescribeKeys {
                    request,
                    codes: Vec::new(),
                },
            });
        }
    }
    retire_canceled_keyboard_sources(state, runtime);
    desktop_actions(effects)
}

pub(super) fn settle_onscreen_keyboard(state: &mut DesktopState) -> DesktopAction {
    KEYBOARD.with(|runtime| settle_keyboard_runtime(state, &mut runtime.borrow_mut()))
}
/// Publish only after scene settlement installed the geometry it actually drew.
/// Model cleanup and description requests are settled earlier in the response.
pub(super) fn settle_onscreen_keyboard_region(state: &mut DesktopState) -> DesktopAction {
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        // Scene settlement cleared the response's deadlines. Only a live model
        // repeat buys another wake; geometry publication itself needs none.
        if let Some(until) = runtime.model.next_wake() {
            request_wake(state, until.max(MIN_DESKTOP_WAKE_MICROS));
        }
        let policy = seeddesk_core::desktop_protocol::ShellInputPolicy {
            regions: if runtime.model.visible {
                runtime
                    .geometry
                    .panel
                    .map(
                        |rectangle| seeddesk_core::desktop_protocol::ShellInputRegion {
                            id: 0x4f534b,
                            epoch: runtime.model.surface_epoch,
                            rectangle,
                        },
                    )
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            },
        };
        if policy != runtime.policy && policy.validate().is_ok() {
            runtime.policy = policy.clone();
            return DesktopAction::ConfigureShellInput { policy };
        }
        DesktopAction::None
    })
}

pub(super) fn reset_onscreen_keyboard() {
    KEYBOARD.with(|runtime| *runtime.borrow_mut() = KeyboardRuntime::default());
    reset_local_compose();
    SHORTCUT_KEY_SOURCES.with(|sources| *sources.borrow_mut() = ShortcutKeySources::default());
    KEY_SOURCE_CONTEXT.with(|context| context.set(ShortcutInputSource::Physical));
    SWITCHER_SOURCE.with(|source| source.set(None));
    SUPER_TAP_SOURCES.with(|sources| sources.borrow_mut().clear());
}

pub(super) fn keyboard_action(state: &mut DesktopState, action: KeyboardAction) -> DesktopAction {
    if !permitted(state) {
        return DesktopAction::None;
    }
    match action {
        KeyboardAction::Show | KeyboardAction::Hide | KeyboardAction::Toggle => {
            let before = generation_state(state).onscreen_keyboard_visible;
            let on = match action {
                KeyboardAction::Show => true,
                KeyboardAction::Hide => false,
                _ => !before,
            };
            update_generation_state(state, |generation| {
                generation.onscreen_keyboard_visible = on
            });
            reset_local_compose();
            settle_onscreen_keyboard(state)
        }
        KeyboardAction::Layer(layer) => KEYBOARD.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            reset_local_compose();
            routing(runtime.model.layer(layer))
        }),
        KeyboardAction::Key(_) => DesktopAction::None, // Needs a captured contact.
    }
}

fn key_label(
    legend: &seeddesk_core::desktop_protocol::KeyLegend,
    language: seeddesk_locale::Language,
) -> String {
    if legend.keysym == 0 {
        return String::new();
    }
    if !legend.text.is_empty() {
        return legend.text.clone();
    }
    let de = language == seeddesk_locale::Language::German;
    match legend.symbol_name.as_str() {
        "BackSpace" => if de { "Rücktaste" } else { "Backspace" }.into(),
        "Delete" => if de { "Entfernen" } else { "Delete" }.into(),
        "Return" | "KP_Enter" => if de { "Eingabe" } else { "Enter" }.into(),
        "Escape" => if de { "Abbrechen" } else { "Escape" }.into(),
        "Tab" | "ISO_Left_Tab" => "Tab".into(),
        "Shift_L" | "Shift_R" => if de { "Umschalt" } else { "Shift" }.into(),
        "Control_L" | "Control_R" => "Ctrl".into(),
        "Alt_L" | "Alt_R" => "Alt".into(),
        "Super_L" | "Super_R" | "Meta_L" | "Meta_R" => "Super".into(),
        "Caps_Lock" => if de { "Feststelltaste" } else { "Caps Lock" }.into(),
        "ISO_Level3_Shift" => "AltGr".into(),
        "ISO_Level5_Shift" => if de {
            "Ebene 5 (nicht unterstützt)"
        } else {
            "Level 5 (unsupported)"
        }
        .into(),
        "Mode_switch" => if de {
            "Layoutwechsel (nicht unterstützt)"
        } else {
            "Layout switch (unsupported)"
        }
        .into(),
        "Home" => if de { "Pos1" } else { "Home" }.into(),
        "End" => if de { "Ende" } else { "End" }.into(),
        "Insert" => if de { "Einfügen" } else { "Insert" }.into(),
        "Left" => "←".into(),
        "Right" => "→".into(),
        "Up" => "↑".into(),
        "Down" => "↓".into(),
        "Prior" | "Page_Up" => if de { "Bild ↑" } else { "Page ↑" }.into(),
        "Next" | "Page_Down" => if de { "Bild ↓" } else { "Page ↓" }.into(),
        "space" => if de { "Leerzeichen" } else { "Space" }.into(),
        "dead_acute" => "´".into(),
        "dead_grave" => "`".into(),
        "dead_circumflex" => "^".into(),
        "dead_tilde" => "~".into(),
        "dead_diaeresis" => "¨".into(),
        _ => legend.symbol_name.clone(),
    }
}

fn prepared_key_labels(
    descriptions: &seeddesk_core::desktop_protocol::KeyDescriptionsEvent,
    language: seeddesk_locale::Language,
) -> BTreeMap<u32, KeyboardLabels> {
    descriptions
        .keys
        .iter()
        .map(|key| {
            (
                key.code,
                KeyboardLabels {
                    role: accepted_role(&key.base.symbol_name),
                    base: key_label(&key.base, language),
                    shift: key_label(&key.shift, language),
                    level_three: key
                        .level_three
                        .as_ref()
                        .map(|legend| key_label(legend, language)),
                    shift_level_three: key
                        .shift_level_three
                        .as_ref()
                        .map(|legend| key_label(legend, language)),
                },
            )
        })
        .collect()
}

fn descriptions_are_current(
    state: &DesktopState,
    descriptions: &seeddesk_core::desktop_protocol::KeyDescriptionsEvent,
) -> bool {
    state
        .input_routing
        .keyboard_target
        .is_some_and(|lease| lease.keyboard_epoch == descriptions.keyboard_epoch)
        && descriptions.group == state.keyboard.group
        && descriptions.caps_lock == state.keyboard.caps_lock
        && descriptions.num_lock == state.keyboard.num_lock
}

pub(super) fn receive_input_routing(
    state: &mut DesktopState,
    input: seeddesk_core::desktop_protocol::InputRoutingEvent,
) -> DesktopAction {
    use seeddesk_core::desktop_protocol::{InputRoutingEvent, ShellTouchChange};
    if input.validate().is_err() {
        return DesktopAction::None;
    }
    let settled = settle_onscreen_keyboard(state);
    match input {
        InputRoutingEvent::Changed => settled,
        InputRoutingEvent::DeviceRemoved { device } => {
            direct_input_device_removed(state, device);
            // Compose has no per-device continuation: any removed local device
            // can have supplied its prefix, including an already closed tap.
            reset_local_compose();
            let released = KEYBOARD.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                let mut released = runtime.model.remove_device(device);
                released.extend(runtime.model.retire_device(AGGREGATE_POINTER_DEVICE, true));
                runtime.pointer.remove(&None);
                runtime.clicks.retain(|contact, _| contact.device != device);
                runtime
                    .touch_started
                    .retain(|contact, _| contact.device != device);
                runtime
                    .pen_started
                    .retain(|contact, _| contact.device != device);
                runtime
                    .pen_triggers
                    .retain(|contact, _| contact.device != device);
                runtime
                    .pen_positions
                    .retain(|(owner, _), _| *owner != device);
                retire_canceled_keyboard_sources(state, &mut runtime);
                routing(released)
            });
            desktop_actions([settled, released])
        }
        InputRoutingEvent::ClientContact {
            window,
            client_connection,
            source,
            time,
        } => desktop_actions([
            settled,
            direct_client_contact(state, window, client_connection, source, time),
        ]),
        InputRoutingEvent::KeyDescriptions { descriptions } => {
            let language = persistent_state(state).locale.language;
            if !descriptions_are_current(state, &descriptions) {
                return settled;
            }
            let released = KEYBOARD.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                if descriptions.request.is_some()
                    && descriptions.request != runtime.description_request
                {
                    return Vec::new();
                }
                if runtime
                    .model
                    .group
                    .is_some_and(|group| group != descriptions.group)
                {
                    reset_local_compose();
                }
                let labels = prepared_key_labels(&descriptions, language);
                runtime.raw_descriptions = Some(descriptions.clone());
                runtime.label_language = Some(language);
                runtime.model.descriptions(
                    descriptions.keyboard_epoch,
                    descriptions.group,
                    labels,
                    KeyboardSelectors {
                        caps: descriptions.caps_lock,
                        num: descriptions.num_lock,
                        ..KeyboardSelectors::default()
                    },
                )
            });
            desktop_actions([settled, routing(released)])
        }
        InputRoutingEvent::VirtualSourceEnded {
            source,
            origin,
            target,
        } => {
            let ended = KEYBOARD.with(|runtime| {
                runtime
                    .borrow_mut()
                    .model
                    .source_ended(source, origin, target)
            });
            if ended {
                retire_virtual_controller_source(state, source);
            }
            settled
        }
        InputRoutingEvent::VirtualKey {
            source,
            origin,
            target,
            key,
        } => {
            let valid = target.target
                == seeddesk_core::desktop_protocol::KeyInputTarget::Generation
                && !(key.remote && InteractionRoute::of(state).local_only())
                && KEYBOARD.with(|runtime| {
                    runtime
                        .borrow_mut()
                        .model
                        .accept_delivery(source, origin, target, key)
                });
            if !valid {
                return settled;
            }
            let before = shell_text_input_target(state);
            // Preserve synthetic provenance through local policy. Lock inputs
            // are consumed even when they edit or submit nothing.
            let action = if InteractionRoute::of(state).keyboard() == InteractionOwner::Lock {
                with_key_snapshot(state, key, |state| {
                    with_virtual_source(source, || handle_lock_key(state, key).0)
                })
            } else if InteractionRoute::of(state).keyboard() == InteractionOwner::Shell {
                handle_virtual_controller_key(state, source, key, false).0
            } else {
                DesktopAction::None
            };
            let context = settle_shell_text_input(state);
            if let (Some(before), Some(after)) = (before, shell_text_input_target(state)) {
                KEYBOARD.with(|runtime| {
                    runtime
                        .borrow_mut()
                        .model
                        .follow_local_edit(before.into(), after.into())
                });
            }
            desktop_actions([settled, action, context])
        }
        InputRoutingEvent::Touch { input } => {
            let contact = match input.change {
                ShellTouchChange::Down { contact, .. }
                | ShellTouchChange::Motion { contact, .. }
                | ShellTouchChange::Up { contact }
                | ShellTouchChange::Cancel { contact, .. } => Some(KeyboardContact {
                    device: input.device,
                    contact,
                    stream: input.time.epoch,
                    tool: None,
                    remote: None,
                }),
                ShellTouchChange::Frame => None,
            };
            let Some(contact) = contact else {
                return settled;
            };
            let claimed = KEYBOARD.with(|runtime| {
                let runtime = runtime.borrow();
                match input.change {
                    ShellTouchChange::Down { position, .. } => {
                        runtime
                            .geometry
                            .at(position, runtime.model.visible)
                            .is_some()
                            || (runtime.model.visible
                                && runtime
                                    .geometry
                                    .panel
                                    .is_some_and(|panel| panel.contains(position)))
                    }
                    _ => runtime.touch_started.contains_key(&contact),
                }
            });
            if !claimed {
                return desktop_actions([settled, direct_shell_touch(state, input)]);
            }
            let mut activate = None;
            let routed = KEYBOARD.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                if !matches!(input.change, ShellTouchChange::Down { .. })
                    && runtime
                        .touch_started
                        .get(&contact)
                        .is_none_or(|(started, target)| {
                            input.time.micros < *started || input.target != *target
                        })
                {
                    return DesktopAction::None;
                }
                match input.change {
                    ShellTouchChange::Down { position, .. } => {
                        if runtime.touch_started.contains_key(&contact)
                            || runtime.touch_started.len() >= MAX_CONTACTS
                        {
                            return DesktopAction::None;
                        }
                        runtime
                            .touch_started
                            .insert(contact, (input.time.micros, input.target));
                        if let Some(action) = runtime.geometry.at(position, runtime.model.visible) {
                            if let KeyboardAction::Key(code) = action {
                                routing(runtime.model.press(contact, input.target, code))
                            } else {
                                runtime.clicks.insert(contact, (input.target, action));
                                DesktopAction::None
                            }
                        } else {
                            DesktopAction::None
                        }
                    }
                    ShellTouchChange::Motion { position, .. } => {
                        if runtime.clicks.get(&contact).is_some_and(|(_, action)| {
                            runtime.geometry.at(position, runtime.model.visible) != Some(*action)
                        }) {
                            runtime.clicks.remove(&contact);
                        }
                        DesktopAction::None
                    }
                    ShellTouchChange::Up { .. } => {
                        runtime.touch_started.remove(&contact);
                        if let Some((target, action)) = runtime.clicks.remove(&contact) {
                            if target == input.target {
                                activate = Some(action);
                            }
                        }
                        routing(runtime.model.release(contact, input.target, false))
                    }
                    ShellTouchChange::Cancel { .. } => {
                        runtime.touch_started.remove(&contact);
                        runtime.clicks.remove(&contact);
                        routing(runtime.model.release(contact, input.target, true))
                    }
                    ShellTouchChange::Frame => DesktopAction::None,
                }
            });
            let activated =
                activate.map_or(DesktopAction::None, |action| keyboard_action(state, action));
            desktop_actions([settled, routed, activated])
        }
        InputRoutingEvent::Tablet { target, input } => {
            let input = *input;
            use seeddesk_core::desktop_protocol::DesktopTabletChange;
            let contact = KeyboardContact {
                device: input.device,
                contact: 0,
                stream: input.time.epoch,
                tool: Some(input.tool),
                remote: None,
            };
            let id = (input.device, input.tool);
            let trigger = pen_trigger(input.change);
            let claimed = KEYBOARD.with(|runtime| {
                let runtime = runtime.borrow();
                runtime.pen_started.contains_key(&contact)
                    || trigger.is_some_and(|(_, down)| down)
                        && runtime
                            .pen_positions
                            .get(&id)
                            .is_some_and(|(time, position)| {
                                input.time.elapsed_since(*time).is_some()
                                    && (runtime
                                        .geometry
                                        .at(*position, runtime.model.visible)
                                        .is_some()
                                        || (runtime.model.visible
                                            && runtime
                                                .geometry
                                                .panel
                                                .is_some_and(|panel| panel.contains(*position))))
                            })
            });
            let direct = if !claimed
                || matches!(
                    input.change,
                    DesktopTabletChange::Cancel { .. }
                        | DesktopTabletChange::ProximityOut
                        | DesktopTabletChange::Removed
                ) {
                direct_shell_tablet(state, target, input)
            } else {
                DesktopAction::None
            };
            let mut activate = None;
            let action = KEYBOARD.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                if runtime
                    .pen_started
                    .get(&contact)
                    .is_some_and(|(started, captured)| {
                        input.time.micros < *started || target != *captured
                    })
                {
                    return DesktopAction::None;
                }
                match input.change {
                    DesktopTabletChange::ProximityIn { axes }
                    | DesktopTabletChange::Axes { axes } => {
                        if let Some(position) = axes.position {
                            let current = runtime.pen_positions.get(&id).is_none_or(|(time, _)| {
                                input.time.elapsed_since(*time).is_some()
                                    || (matches!(
                                        input.change,
                                        DesktopTabletChange::ProximityIn { .. }
                                    ) && input.time.epoch > time.epoch)
                            });
                            if current
                                && (runtime.pen_positions.len()
                                    < seeddesk_core::desktop_protocol::MAX_TABLET_TOOLS
                                    || runtime.pen_positions.contains_key(&id))
                            {
                                runtime.pen_positions.insert(id, (input.time, position));
                                if runtime.clicks.get(&contact).is_some_and(|(_, action)| {
                                    runtime.geometry.at(position, runtime.model.visible)
                                        != Some(*action)
                                }) {
                                    runtime.clicks.remove(&contact);
                                }
                            }
                        }
                        DesktopAction::None
                    }
                    DesktopTabletChange::Tip { .. } | DesktopTabletChange::Button { .. } => {
                        let (trigger, down) = trigger.expect("tip or logical button");
                        if !claimed {
                            return DesktopAction::None;
                        }
                        if down {
                            if !runtime.pen_started.contains_key(&contact)
                                && runtime.pen_started.len() >= MAX_CONTACTS
                            {
                                return DesktopAction::None;
                            }
                            let triggers = runtime.pen_triggers.entry(contact).or_default();
                            if triggers.contains_key(&trigger) {
                                return DesktopAction::None;
                            }
                            let primary = triggers.keys().any(|trigger| trigger.primary());
                            triggers.insert(trigger, input.time.micros);
                            runtime
                                .pen_started
                                .entry(contact)
                                .or_insert((input.time.micros, target));
                            if primary || !trigger.primary() {
                                return DesktopAction::None;
                            }
                            let position = runtime
                                .pen_positions
                                .get(&id)
                                .map(|(_, position)| *position);
                            match position.and_then(|position| {
                                runtime.geometry.at(position, runtime.model.visible)
                            }) {
                                Some(KeyboardAction::Key(code)) => {
                                    routing(runtime.model.press(contact, target, code))
                                }
                                Some(action) if runtime.clicks.len() < MAX_CONTACTS => {
                                    runtime.clicks.insert(contact, (target, action));
                                    DesktopAction::None
                                }
                                _ => DesktopAction::None,
                            }
                        } else {
                            let Some(triggers) = runtime.pen_triggers.get_mut(&contact) else {
                                return DesktopAction::None;
                            };
                            if triggers
                                .get(&trigger)
                                .is_none_or(|pressed| input.time.micros < *pressed)
                            {
                                return DesktopAction::None;
                            }
                            triggers.remove(&trigger);
                            let primary = triggers.keys().any(|trigger| trigger.primary());
                            if triggers.is_empty() {
                                runtime.pen_triggers.remove(&contact);
                                runtime.pen_started.remove(&contact);
                            }
                            if primary || !trigger.primary() {
                                return DesktopAction::None;
                            }
                            if let Some((captured, action)) = runtime.clicks.remove(&contact) {
                                if captured == target {
                                    activate = Some(action);
                                }
                            }
                            routing(runtime.model.release(contact, target, false))
                        }
                    }
                    DesktopTabletChange::Cancel { .. }
                    | DesktopTabletChange::ProximityOut
                    | DesktopTabletChange::Removed => {
                        if runtime
                            .pen_positions
                            .get(&id)
                            .is_none_or(|(time, _)| input.time.elapsed_since(*time).is_some())
                        {
                            runtime.pen_positions.remove(&id);
                        }
                        runtime.pen_started.remove(&contact);
                        runtime.pen_triggers.remove(&contact);
                        runtime.clicks.remove(&contact);
                        routing(runtime.model.release(contact, target, true))
                    }
                    DesktopTabletChange::Frame => DesktopAction::None,
                }
            });
            desktop_actions([
                settled,
                direct,
                action,
                activate.map_or(DesktopAction::None, |action| keyboard_action(state, action)),
            ])
        }
    }
}

pub(super) fn keyboard_pointer_button(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    keyboard_pointer_button_from(state, button, direction, VirtualKeyOrigin::Local)
}
pub(super) fn keyboard_pointer_button_from(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
    origin: VirtualKeyOrigin,
) -> Option<DesktopAction> {
    if button != PRIMARY_POINTER_BUTTON
        || (direction == DesktopPointerButtonState::Pressed && !permitted(state))
    {
        return None;
    }
    let allowed = permitted(state)
        && !(matches!(origin, VirtualKeyOrigin::Remote { .. }) && generation_state(state).locked());
    if direction == DesktopPointerButtonState::Pressed && !allowed {
        return Some(DesktopAction::None);
    }
    let remote = match origin {
        VirtualKeyOrigin::Local => None,
        VirtualKeyOrigin::Remote { input } => Some(input),
    };
    let mut activate = None;
    let result = KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let contact = KeyboardContact {
            device: AGGREGATE_POINTER_DEVICE,
            contact: 0,
            stream: runtime.model.surface_epoch,
            tool: None,
            remote,
        };
        let region = ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: runtime.model.surface_epoch,
        };
        match direction {
            DesktopPointerButtonState::Pressed => {
                if runtime.pointer.contains_key(&remote) {
                    return Some(DesktopAction::None);
                }
                let action = runtime.geometry.at(state.pointer, runtime.model.visible);
                if action.is_none()
                    && !(runtime.model.visible
                        && runtime
                            .geometry
                            .panel
                            .is_some_and(|panel| panel.contains(state.pointer)))
                {
                    return None;
                }
                let epoch = runtime.model.surface_epoch;
                runtime.pointer.insert(remote, (action, epoch));
                Some(match action {
                    Some(KeyboardAction::Key(code)) => {
                        routing(runtime.model.press_from(contact, region, code, origin))
                    }
                    _ => DesktopAction::None,
                })
            }
            DesktopPointerButtonState::Released => {
                let (action, epoch) = runtime.pointer.remove(&remote)?;
                let matching = allowed
                    && epoch == runtime.model.surface_epoch
                    && action.is_some()
                    && runtime.geometry.at(state.pointer, runtime.model.visible) == action;
                if matching && !matches!(action, Some(KeyboardAction::Key(_))) {
                    activate = action;
                }
                Some(routing(runtime.model.release(contact, region, !matching)))
            }
        }
    });
    result.map(|routed| {
        desktop_actions([
            routed,
            activate.map_or(DesktopAction::None, |action| keyboard_action(state, action)),
        ])
    })
}

/// A shell activation gets its own short-lived model contact. This is
/// an internal contact namespace, never a device observation or user intent.
/// It must not borrow or release the independently held physical mouse contact.
pub(super) fn keyboard_synthesized_activation(
    state: &mut DesktopState,
    at: Point,
) -> Option<DesktopAction> {
    let (action, panel) = KEYBOARD.with(|runtime| {
        let runtime = runtime.borrow();
        (
            runtime.geometry.at(at, runtime.model.visible),
            runtime.model.visible
                && runtime
                    .geometry
                    .panel
                    .is_some_and(|panel| panel.contains(at)),
        )
    });
    if action.is_none() && !panel {
        return None;
    }
    let route = InteractionRoute::of(state);
    if !matches!(
        route.keyboard(),
        InteractionOwner::Shell | InteractionOwner::Lock
    ) || route.pointer() != route.keyboard()
    {
        return Some(DesktopAction::None);
    }
    let origin = match current_key_source() {
        ShortcutInputSource::Physical => Some(VirtualKeyOrigin::Local),
        ShortcutInputSource::Remote(input) if input != 0 => {
            Some(VirtualKeyOrigin::Remote { input })
        }
        ShortcutInputSource::Remote(_) => None,
        ShortcutInputSource::Virtual(source) => KEYBOARD.with(|runtime| {
            runtime
                .borrow()
                .model
                .deliveries
                .get(&source)
                .map(|delivery| delivery.origin)
        }),
    };
    let Some(origin) = origin else {
        return Some(DesktopAction::None);
    };
    // The reader refuses the curtain before reaching this seam. The existing
    // physical keyboard ring may still press its lock-screen controls; a
    // remote or virtual caller cannot acquire that permission here.
    if route.local_only()
        && !(route.keyboard() == InteractionOwner::Lock
            && current_key_source() == ShortcutInputSource::Physical)
    {
        return Some(DesktopAction::None);
    }
    Some(match action {
        Some(KeyboardAction::Key(code)) => KEYBOARD.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let contact = KeyboardContact {
                device: AGGREGATE_POINTER_DEVICE,
                contact: 1,
                stream: runtime.model.surface_epoch,
                tool: None,
                remote: origin_id(origin),
            };
            let region = ShellInputTarget::Region {
                id: 0x4f534b,
                epoch: runtime.model.surface_epoch,
            };
            let mut actions = runtime.model.press_from(contact, region, code, origin);
            actions.extend(runtime.model.release(contact, region, false));
            retire_canceled_keyboard_sources(state, &mut runtime);
            routing(actions)
        }),
        Some(action) => keyboard_action(state, action),
        None => DesktopAction::None,
    })
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum KeyboardVisibilityRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        visible: bool,
    },
}
pub(super) fn handle_onscreen_keyboard_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<KeyboardVisibilityRequest>(body) else {
        return DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: br#"{"result":"unavailable","version":1}"#.to_vec(),
        };
    };
    let (service, version, visible) = match call {
        KeyboardVisibilityRequest::Query { service, version } => (service, version, None),
        KeyboardVisibilityRequest::Set {
            service,
            version,
            visible,
        } => (service, version, Some(visible)),
    };
    let compatible = service == "onscreen_keyboard"
        && version == 1
        && !descriptor
        && permitted(state)
        && !generation_state(state).locked();
    let action = if compatible {
        visible.map_or(DesktopAction::None, |visible| {
            keyboard_action(
                state,
                if visible {
                    KeyboardAction::Show
                } else {
                    KeyboardAction::Hide
                },
            )
        })
    } else {
        DesktopAction::None
    };
    let body = if compatible {
        serde_json::json!({"result":"keyboard","version":1,"visible":generation_state(state).onscreen_keyboard_visible})
    } else {
        serde_json::json!({"result":"unavailable","version":1})
    };
    desktop_actions([
        action,
        DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: serde_json::to_vec(&body).expect("keyboard visibility reply"),
        },
    ])
}

pub(super) fn advance_onscreen_keyboard(
    state: &mut DesktopState,
    elapsed_micros: u64,
) -> DesktopAction {
    let settled = settle_onscreen_keyboard(state);
    let repeated =
        KEYBOARD.with(|runtime| routing(runtime.borrow_mut().model.advance(elapsed_micros)));
    desktop_actions([settled, repeated])
}

pub(super) fn suspend_onscreen_keyboard() -> DesktopAction {
    reset_local_compose();
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.clicks.clear();
        runtime.touch_started.clear();
        runtime.pen_started.clear();
        runtime.pen_triggers.clear();
        runtime.pointer.clear();
        routing(runtime.model.cancel())
    })
}

/// Call from InputStreamEnded before any stale release could be unwrapped.
pub(super) fn keyboard_input_stream_ended(state: &mut DesktopState, input: u64) -> DesktopAction {
    let released = KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let released = runtime.model.end_origin(input);
        runtime.pointer.remove(&Some(input));
        retire_canceled_keyboard_sources(state, &mut runtime);
        routing(released)
    });
    retire_shortcut_input_source(state, ShortcutInputSource::Remote(input));
    retire_controller_gestures(state, ShortcutInputSource::Remote(input));
    released
}

#[cfg(test)]
mod controller_tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{
        InputRoutingEvent, KeyDescription, KeyDescriptionsEvent, KeyInputTarget, KeyLegend,
        ShellTouchChange, ShellTouchEvent,
    };
    fn state() -> DesktopState {
        reset_onscreen_keyboard();
        clear_lock_conversation();
        let mut state = super::super::tests::desk_state();
        state.input_routing.keyboard_target = Some(KeyInputLease {
            target: KeyInputTarget::Generation,
            epoch: 1,
            keyboard_epoch: 1,
        });
        keyboard_action(&mut state, KeyboardAction::Show);
        let legend = |text: &str, keysym| KeyLegend {
            keysym,
            symbol_name: text.into(),
            text: text.into(),
        };
        receive_input_routing(
            &mut state,
            InputRoutingEvent::KeyDescriptions {
                descriptions: KeyDescriptionsEvent {
                    request: None,
                    keyboard_epoch: 1,
                    group: 0,
                    shift: false,
                    level_three: false,
                    caps_lock: false,
                    num_lock: false,
                    control: false,
                    alt: false,
                    logo: false,
                    keys: vec![KeyDescription {
                        code: 30,
                        base: legend("a", 0x61),
                        shift: legend("A", 0x41),
                        level_three: Some(legend("@", 0x40)),
                        shift_level_three: Some(legend("@", 0x40)),
                    }],
                },
            },
        );
        install_keyboard_geometry(KeyboardGeometry {
            panel: Some(Rect {
                x: 0,
                y: 400,
                width: 300,
                height: 100,
            }),
            controls: vec![(
                KeyboardAction::Key(30),
                Rect {
                    x: 0,
                    y: 400,
                    width: 100,
                    height: 100,
                },
            )],
            access: vec![Rect {
                x: 300,
                y: 400,
                width: 100,
                height: 100,
            }],
        });
        state
    }
    fn touch(
        state: &mut DesktopState,
        epoch: u64,
        micros: u64,
        change: ShellTouchChange,
    ) -> DesktopAction {
        let region = ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: keyboard_view(state).surface_epoch,
        };
        receive_input_routing(
            state,
            InputRoutingEvent::Touch {
                input: ShellTouchEvent {
                    device: 7,
                    target: region,
                    time: InputTime { epoch, micros },
                    change,
                    press_sequence: None,
                },
            },
        )
    }

    fn emitted_key(action: &DesktopAction, code: u32) -> Option<VirtualKeyInput> {
        fn collect(action: &DesktopAction, code: u32, found: &mut Vec<VirtualKeyInput>) {
            match action {
                DesktopAction::InputRouting {
                    input: InputRoutingAction::VirtualKey { input },
                } if input.code == code && input.state == ShortcutKeyState::Pressed => {
                    found.push(*input)
                }
                DesktopAction::Batch { actions } => {
                    for action in actions {
                        collect(action, code, found);
                    }
                }
                DesktopAction::SetTextInput { context } => {
                    if let Some(input) = context {
                        assert!(!input.context.sensitive);
                        assert!(input.context.validate().is_ok());
                    }
                }
                DesktopAction::ConfigureShellInput { .. }
                | DesktopAction::InputRouting { .. }
                | DesktopAction::None => {}
                other => panic!("Unexpected keyboard action: {other:?}"),
            }
        }
        let mut found = Vec::new();
        collect(action, code, &mut found);
        assert!(found.len() <= 1, "Duplicate key press in {action:?}");
        found.pop()
    }

    #[test]
    fn delayed_shift_snapshot_and_description_never_extend_later_pointer_selection() {
        let mut state = state();
        reset_menu_session();
        update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
        update_menu_query(|editor| {
            editor.insert_str("abcdef");
        });
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        let input = emitted_key(&down, 30).unwrap();
        touch(&mut state, 1, 101, ShellTouchChange::Up { contact: 0 });
        let up = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: false,
            keysym: 0xffe1,
            other_modifiers: false,
            modifiers: ShortcutModifiers::default(),
            evdev_code: 42,
            state: ShortcutKeyState::Released,
            broker_owned: false,
            text: None,
        };
        handle_key(&mut state, up, None);
        let mut old = KEYBOARD.with(|runtime| runtime.borrow().raw_descriptions.clone().unwrap());
        old.shift = true;
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualKey {
                source: input.source,
                origin: input.origin,
                target: input.target,
                key: KeyPress {
                    press_serial: 0,
                    physical_modifiers: None,
                    remote: false,
                    keysym: 0x41,
                    evdev_code: 30,
                    state: ShortcutKeyState::Pressed,
                    text: Some('A'),
                    modifiers: ShortcutModifiers {
                        shift: true,
                        ..ShortcutModifiers::default()
                    },
                    other_modifiers: false,
                    broker_owned: false,
                },
            },
        );
        receive_input_routing(
            &mut state,
            InputRoutingEvent::KeyDescriptions { descriptions: old },
        );
        assert!(!held_modifiers().shift && !keyboard_view(&state).shift);
        assert!(menu_session().editor.text().ends_with('A'));
        let layout = menu_layout(ShellOutput::sized(state.outputs[0])).unwrap();
        press_menu_search(
            &layout,
            Point {
                x: f64::from(layout.search_text.x) + 1.0,
                y: f64::from(layout.search.y) + 1.0,
            },
            PRIMARY_POINTER_BUTTON,
        );
        assert_eq!(menu_session().editor.caret(), 0);
        assert!(menu_session().editor.selected_text().is_none());
        end_menu_search_drag();
        reset_menu_session();
    }

    #[test]
    fn caps_stale_description_keeps_known_delivery_without_guessing_captions() {
        let mut state = state();
        let mut descriptions =
            KEYBOARD.with(|runtime| runtime.borrow().raw_descriptions.clone().unwrap());
        state.keyboard.caps_lock = true;
        receive_input_routing(
            &mut state,
            InputRoutingEvent::KeyDescriptions {
                descriptions: descriptions.clone(),
            },
        );
        let view = keyboard_view(&state);
        assert!(view.caps && !view.labels_current);
        let key = view
            .rows
            .into_iter()
            .flatten()
            .find(|key| key.code == 30)
            .unwrap();
        assert!(key.enabled);
        assert_eq!(key.label, "…");
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        assert_eq!(emitted_key(&down, 30).unwrap().code, 30);
        touch(&mut state, 1, 101, ShellTouchChange::Up { contact: 0 });
        descriptions.caps_lock = true;
        descriptions.keys[0].base.text = "A".into();
        descriptions.keys[0].base.symbol_name = "A".into();
        descriptions.keys[0].base.keysym = 0x41;
        receive_input_routing(
            &mut state,
            InputRoutingEvent::KeyDescriptions { descriptions },
        );
        assert!(keyboard_view(&state).labels_current);
        assert_eq!(keyboard_view(&state).rows[2][1].label, "A");
    }

    #[test]
    fn closed_altgr_chord_keeps_key_snapshot_after_current_selectors_release() {
        let mut state = state();
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        settle_onscreen_keyboard(&mut state);
        let mut descriptions =
            KEYBOARD.with(|runtime| runtime.borrow().raw_descriptions.clone().unwrap());
        let selector = KeyLegend {
            keysym: 0xfe03,
            symbol_name: "ISO_Level3_Shift".into(),
            text: String::new(),
        };
        descriptions.keys.push(KeyDescription {
            code: ALTGR,
            base: selector.clone(),
            shift: selector,
            level_three: None,
            shift_level_three: None,
        });
        receive_input_routing(
            &mut state,
            InputRoutingEvent::KeyDescriptions { descriptions },
        );
        KEYBOARD.with(|runtime| {
            runtime.borrow_mut().geometry.controls.push((
                KeyboardAction::Key(ALTGR),
                Rect {
                    x: 100,
                    y: 400,
                    width: 100,
                    height: 100,
                },
            ))
        });
        touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 120.0, y: 420.0 },
            },
        );
        touch(&mut state, 1, 101, ShellTouchChange::Up { contact: 0 });
        let down = touch(
            &mut state,
            1,
            200,
            ShellTouchChange::Down {
                contact: 1,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        let input = emitted_key(&down, 30).unwrap();
        assert!(emitted_key(&down, ALTGR).is_some());
        touch(&mut state, 1, 201, ShellTouchChange::Up { contact: 1 });
        assert!(!state.input_routing.level_three && !state.keyboard.other_modifiers);
        for (code, keysym, text) in [(ALTGR, 0xfe03, None), (30, 0x40, Some('@'))] {
            receive_input_routing(
                &mut state,
                InputRoutingEvent::VirtualKey {
                    source: input.source,
                    origin: input.origin,
                    target: input.target,
                    key: KeyPress {
                        press_serial: 0,
                        physical_modifiers: None,
                        remote: false,
                        keysym,
                        evdev_code: code,
                        state: ShortcutKeyState::Pressed,
                        text,
                        modifiers: ShortcutModifiers {
                            alt: true,
                            ..ShortcutModifiers::default()
                        },
                        other_modifiers: true,
                        broker_owned: false,
                    },
                },
            );
            assert_eq!(held_modifiers(), state.input_routing.modifiers);
            assert!(!state.keyboard.other_modifiers);
        }
        assert_eq!(take_lock_secret().unwrap().as_str(), "@");
        clear_lock_conversation();
    }
    #[test]
    fn touch_key_preserves_window_focus_and_stale_slot_release_cannot_end_a_new_hold() {
        let mut state = state();
        let focus = state.focused_window;
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        assert_eq!(state.focused_window, focus);
        assert!(emitted_key(&down, 30).is_some());
        touch(&mut state, 1, 110, ShellTouchChange::Up { contact: 0 });
        touch(
            &mut state,
            1,
            200,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        touch(&mut state, 1, 150, ShellTouchChange::Up { contact: 0 });
        assert_eq!(
            KEYBOARD.with(|runtime| runtime.borrow().model.contacts.len()),
            1
        );
        touch(
            &mut state,
            1,
            210,
            ShellTouchChange::Cancel {
                contact: 0,
                reason: seeddesk_core::desktop_protocol::InputCancelReason::LostContact,
            },
        );
        assert_eq!(
            KEYBOARD.with(|runtime| runtime.borrow().model.contacts.len()),
            0
        );
    }
    #[test]
    fn synthetic_lock_key_needs_the_exact_live_owned_source_and_never_exposes_secret() {
        let mut state = state();
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        settle_onscreen_keyboard(&mut state);
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        let input = emitted_key(&down, 30).unwrap_or_else(|| panic!("{down:?}"));
        let key = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: false,
            other_modifiers: false,
            keysym: 0x61,
            modifiers: Default::default(),
            evdev_code: 30,
            state: ShortcutKeyState::Pressed,
            broker_owned: false,
            text: Some('a'),
        };
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualKey {
                source: input.source + 1,
                origin: input.origin,
                target: input.target,
                key,
            },
        );
        assert_eq!(lock_secret_length(), 0);
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualKey {
                source: input.source,
                origin: input.origin,
                target: input.target,
                key,
            },
        );
        assert_eq!(lock_secret_length(), 1);
        assert!(!serde_json::to_string(&state.generation_state)
            .unwrap()
            .contains("secret"));
        keyboard_action(&mut state, KeyboardAction::Hide);
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualKey {
                source: input.source,
                origin: input.origin,
                target: input.target,
                key,
            },
        );
        assert_eq!(lock_secret_length(), 1);
        clear_lock_conversation();
    }
    #[test]
    fn local_compose_spans_closed_contacts_and_hide_retires_the_sequence() {
        let mut state = state();
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        settle_onscreen_keyboard(&mut state);
        let observation = lock_authentication_observation(&state);
        let scope = ComposeScope {
            lease: state.input_routing.keyboard_target,
            owner: observation.scope,
            reset: observation.reset_sequence,
            editor: local_editor_revision(),
            group: state.keyboard.group,
        };
        SECURE_COMPOSE.with(|held| {
            *held.borrow_mut() = Some((
                scope,
                super::compose_tests::compose(b"<dead_acute> <e> : \"e\\314\\201\"\n"),
            ))
        });
        let tap = |state: &mut DesktopState, time, keysym, text| {
            let down = touch(
                state,
                1,
                time,
                ShellTouchChange::Down {
                    contact: 0,
                    position: Point { x: 20.0, y: 420.0 },
                },
            );
            let input = emitted_key(&down, 30).unwrap_or_else(|| panic!("{down:?}"));
            touch(state, 1, time + 1, ShellTouchChange::Up { contact: 0 });
            receive_input_routing(
                state,
                InputRoutingEvent::VirtualKey {
                    source: input.source,
                    origin: input.origin,
                    target: input.target,
                    key: KeyPress {
                        press_serial: 0,
                        physical_modifiers: None,
                        remote: false,
                        other_modifiers: true,
                        keysym,
                        text,
                        evdev_code: 30,
                        state: ShortcutKeyState::Pressed,
                        broker_owned: false,
                        modifiers: ShortcutModifiers {
                            alt: true,
                            ..ShortcutModifiers::default()
                        },
                    },
                },
            );
            assert_eq!(held_modifiers(), state.input_routing.modifiers);
            assert!(!state.keyboard.other_modifiers);
        };
        tap(&mut state, 100, 0xfe51, None);
        assert_eq!(lock_secret_length(), 0);
        tap(&mut state, 150, 0, Some('x'));
        assert_eq!(lock_secret_length(), 0);
        tap(&mut state, 200, 0x65, Some('e'));
        assert_eq!(take_lock_secret().unwrap().as_str(), "e\u{301}");
        tap(&mut state, 300, 0xfe51, None);
        keyboard_action(&mut state, KeyboardAction::Hide);
        keyboard_action(&mut state, KeyboardAction::Show);
        tap(&mut state, 400, 0x65, Some('e'));
        assert_eq!(take_lock_secret().unwrap().as_str(), "e");
        clear_lock_conversation();
    }

    #[test]
    fn secure_selection_change_rejects_a_queued_old_field_key() {
        let mut state = state();
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        insert_lock_text(&mut state, "seed");
        settle_onscreen_keyboard(&mut state);
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        let input = emitted_key(&down, 30).unwrap_or_else(|| panic!("{down:?}"));
        select_lock_secret();
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualKey {
                source: input.source,
                origin: input.origin,
                target: input.target,
                key: KeyPress {
                    press_serial: 0,
                    physical_modifiers: None,
                    remote: false,
                    other_modifiers: false,
                    keysym: 0x61,
                    evdev_code: 30,
                    state: ShortcutKeyState::Pressed,
                    text: Some('a'),
                    modifiers: ShortcutModifiers::default(),
                    broker_owned: false,
                },
            },
        );
        assert!(lock_secret_selected());
        assert_eq!(take_lock_secret().unwrap().as_str(), "seed");
        clear_lock_conversation();
    }

    #[test]
    fn delayed_closed_tap_release_and_source_end_leave_no_virtual_hold_or_repeat() {
        let mut state = state();
        let down = touch(
            &mut state,
            1,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position: Point { x: 20.0, y: 420.0 },
            },
        );
        let input = emitted_key(&down, 30).unwrap_or_else(|| panic!("{down:?}"));
        touch(&mut state, 1, 101, ShellTouchChange::Up { contact: 0 });
        for direction in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
            receive_input_routing(
                &mut state,
                InputRoutingEvent::VirtualKey {
                    source: input.source,
                    origin: input.origin,
                    target: input.target,
                    key: KeyPress {
                        press_serial: 0,
                        physical_modifiers: None,
                        remote: false,
                        other_modifiers: false,
                        keysym: 0x61,
                        evdev_code: 30,
                        state: direction,
                        text: (direction == ShortcutKeyState::Pressed).then_some('a'),
                        modifiers: ShortcutModifiers::default(),
                        broker_owned: false,
                    },
                },
            );
        }
        receive_input_routing(
            &mut state,
            InputRoutingEvent::VirtualSourceEnded {
                source: input.source,
                origin: input.origin,
                target: input.target,
            },
        );
        KEYBOARD.with(|runtime| {
            let runtime = runtime.borrow();
            assert!(runtime.model.contacts.is_empty());
            assert!(runtime.model.deliveries.is_empty());
            assert_eq!(runtime.model.next_wake(), None);
        });
    }

    #[test]
    fn visibility_service_query_and_rejected_requests_do_not_change_keyboard_or_save() {
        let mut state = state();
        let before = state.persistent_state.encode();
        let visible = generation_state(&state).onscreen_keyboard_visible;
        handle_onscreen_keyboard_service(
            &mut state,
            7,
            br#"{"operation":"query","service":"onscreen_keyboard","version":1}"#,
            false,
        );
        assert_eq!(generation_state(&state).onscreen_keyboard_visible, visible);
        handle_onscreen_keyboard_service(
            &mut state,
            7,
            br#"{"operation":"set","service":"onscreen_keyboard","version":1,"visible":false}"#,
            true,
        );
        assert_eq!(generation_state(&state).onscreen_keyboard_visible, visible);
        assert_eq!(state.persistent_state, before);
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            handle_onscreen_keyboard_service(&mut state, 8, b"{}", false)
        else {
            panic!("malformed calls still receive a typed refusal")
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["result"],
            "unavailable"
        );
    }
}

#[cfg(test)]
#[path = "onscreen_keyboard_adapter_tests.rs"]
mod adapter_tests;

#[cfg(test)]
#[path = "onscreen_keyboard_local_tests.rs"]
mod local_tests;

#[cfg(test)]
#[path = "onscreen_keyboard_remote_tests.rs"]
mod remote_tests;

#[cfg(test)]
#[path = "onscreen_keyboard_presentation_tests.rs"]
mod presentation_tests;
