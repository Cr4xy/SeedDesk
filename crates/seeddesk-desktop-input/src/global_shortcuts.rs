//! Bounded wire shared by the public portal helper and reloadable policy.
use seeddesk_core::desktop_protocol::{DesktopKeyboard, ShortcutModifiers};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use xkbcommon::xkb;

pub use seeddesk_portal_contract::global_shortcuts::*;

pub fn valid_actions(actions: &[Action]) -> bool {
    let mut ids = BTreeSet::new();
    actions.len() <= MAX_ACTIONS
        && actions.iter().all(|a| {
            bounded_text(&a.id, 128)
                && bounded_text(&a.description, 256)
                && ids.insert(&a.id)
                && a.preferred_trigger
                    .as_ref()
                    .is_none_or(|s| Trigger::parse(s).is_ok())
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub modifiers: ShortcutModifiers,
    pub num: bool,
    pub symbol: xkb::Keysym,
}
impl Trigger {
    pub fn parse(value: &str) -> Result<Self, String> {
        let invalid = || "Choose one key with Ctrl, Alt, Shift, Super or Num Lock.".to_owned();
        if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            return Err(invalid());
        }
        // XDG leaves suffixes after an undocumented character to future
        // syntax. Interpret only the documented prefix, within the input bound.
        let end = value
            .bytes()
            .position(|c| !c.is_ascii_alphanumeric() && c != b'_' && c != b'+')
            .unwrap_or(value.len());
        let mut words = value[..end].split('+').collect::<Vec<_>>();
        let name = words.pop().ok_or_else(invalid)?;
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(invalid());
        }
        let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
        if symbol.raw() == 0 {
            return Err(invalid());
        }
        let mut result = Self {
            modifiers: ShortcutModifiers::default(),
            num: false,
            symbol,
        };
        let mut used = BTreeSet::new();
        for word in words {
            if !used.insert(word) {
                return Err(invalid());
            }
            match word {
                "CTRL" => result.modifiers.ctrl = true,
                "ALT" => result.modifiers.alt = true,
                "SHIFT" => result.modifiers.shift = true,
                "LOGO" => result.modifiers.logo = true,
                "NUM" => result.num = true,
                _ => return Err(invalid()),
            }
        }
        Ok(result)
    }
    pub fn canonical(&self) -> String {
        let mut parts = Vec::new();
        for (on, name) in [
            (self.modifiers.ctrl, "CTRL"),
            (self.modifiers.alt, "ALT"),
            (self.modifiers.shift, "SHIFT"),
            (self.modifiers.logo, "LOGO"),
            (self.num, "NUM"),
        ] {
            if on {
                parts.push(name.to_owned());
            }
        }
        parts.push(xkb::keysym_get_name(self.symbol));
        parts.join("+")
    }
}

/// Compile the seat's accepted declaration, not a US fallback. Base-level
/// matching follows the XDG trigger specification. Upper/lower case key names
/// are equivalent; Shift remains an explicit modifier.
#[derive(Clone)]
pub struct Resolver(Rc<ResolvedLayout>);
struct ResolvedLayout {
    symbols: BTreeMap<u32, xkb::Keysym>,
    codes: BTreeMap<u32, Vec<u32>>,
}
impl Resolver {
    pub fn new(keyboard: &DesktopKeyboard) -> Option<Self> {
        type Cached = (
            seeddesk_core::desktop_protocol::KeyboardPolicy,
            u32,
            Resolver,
        );
        thread_local! { static COMPILED: std::cell::RefCell<Option<Cached>> = const {std::cell::RefCell::new(None)}; }
        let policy = keyboard.policy.as_ref()?;
        COMPILED.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some((_, _, resolver)) = cache
                .as_ref()
                .filter(|(chosen, group, _)| chosen == policy && *group == keyboard.group)
            {
                return Some(resolver.clone());
            }
            let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let map = xkb::Keymap::new_from_names(
                &context,
                &policy.rules,
                &policy.model,
                &policy.layout,
                &policy.variant,
                Some(policy.options.clone()),
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )?;
            let mut symbols = BTreeMap::new();
            let mut codes: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for raw in map.min_keycode().raw()..=map.max_keycode().raw() {
                let Some(code) = raw.checked_sub(8) else {
                    continue;
                };
                let key = xkb::Keycode::new(raw);
                let groups = map.num_layouts_for_key(key);
                if groups == 0 {
                    continue;
                }
                let syms = map.key_get_syms_by_level(key, keyboard.group % groups, 0);
                if syms.len() == 1 && !modifier_symbol(syms[0]) {
                    let symbol = fold_symbol(syms[0]);
                    symbols.insert(code, symbol);
                    codes.entry(symbol.raw()).or_default().push(code);
                }
            }
            let resolver = Self(Rc::new(ResolvedLayout { symbols, codes }));
            *cache = Some((policy.clone(), keyboard.group, resolver.clone()));
            Some(resolver)
        })
    }
    pub fn same_layout(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    pub fn codes(&self, trigger: &Trigger) -> Vec<u32> {
        self.0
            .codes
            .get(&fold_symbol(trigger.symbol).raw())
            .cloned()
            .unwrap_or_default()
    }
    pub fn capture(&self, code: u32, modifiers: ShortcutModifiers, num: bool) -> Option<String> {
        let symbol = *self.0.symbols.get(&code)?;
        Some(
            Trigger {
                modifiers,
                num,
                symbol,
            }
            .canonical(),
        )
    }
}
fn modifier_symbol(symbol: xkb::Keysym) -> bool {
    matches!(
        xkb::keysym_get_name(symbol).as_str(),
        "Shift_L"
            | "Shift_R"
            | "Control_L"
            | "Control_R"
            | "Alt_L"
            | "Alt_R"
            | "Super_L"
            | "Super_R"
            | "Meta_L"
            | "Meta_R"
            | "Hyper_L"
            | "Hyper_R"
            | "Caps_Lock"
            | "Shift_Lock"
            | "Num_Lock"
            | "Mode_switch"
            | "ISO_Level3_Shift"
            | "ISO_Level5_Shift"
            | "ISO_Next_Group"
            | "ISO_Prev_Group"
            | "ISO_First_Group"
            | "ISO_Last_Group"
            | "ISO_Level3_Latch"
            | "ISO_Level3_Lock"
            | "ISO_Level5_Latch"
            | "ISO_Level5_Lock"
    )
}

fn fold_symbol(symbol: xkb::Keysym) -> xkb::Keysym {
    xkb::keysym_from_name(&xkb::keysym_get_name(symbol), xkb::KEYSYM_CASE_INSENSITIVE)
}
